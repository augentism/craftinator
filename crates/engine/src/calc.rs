//! Exact (or near-exact) probability that one currency application produces an
//! item satisfying a condition, without simulation.
//!
//! The roll process (pick a mod count, then add mods one at a time weighted by
//! spawn weight, respecting affix caps and mod groups) is enumerated
//! symbolically. To keep the state space small, mods are lumped:
//!
//! * **relevant** mods (matched by some matcher in the condition) are kept
//!   individually, and split by value interval when the condition has value
//!   thresholds, so per-mod value thresholds are exact;
//! * **linked** mods (irrelevant, but sharing a mod group with a relevant mod,
//!   e.g. low life tiers when the target is T1 life) are lumped per group set,
//!   which is exact because the condition cannot tell them apart;
//! * all other mods go into one bucket per affix. Picking from a bucket removes
//!   the *expected* weight of one of its group sets (Σw²/Σw). That is the
//!   only approximation, and it's flagged in the result.
//!
//! Not supported: `stat` (summed stat) conditions and divine orbs. Use `sim`.

use crate::cond::{CCond, Matcher};
use crate::currency::{self, Currency, Step};
use crate::item::{Item, Rarity, RolledMod};
use crate::pool::{GroupSet, Pool, MAX_STATS};
use anyhow::{anyhow, bail, Result};
use craft_data::Affix;
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Debug)]
pub struct CalcResult {
    pub probability: f64,
    pub approximate: bool,
    pub notes: Vec<String>,
    pub atoms: usize,
    pub memo_states: usize,
}

struct Atom {
    affix: Affix,
    weight: f64,
    rep: RolledMod,
    conflicts: u128,
}

#[derive(Default, Clone, Copy)]
struct Bucket {
    weight: f64,
    removal: f64,
    sets: u32,
    rep: Option<RolledMod>,
}

pub fn probability(pool: &Pool, start: &Item, cur: Currency, cond: &CCond) -> Result<CalcResult> {
    currency::check(cur, pool, start).map_err(|e| anyhow!("{cur} cannot be applied: {e}"))?;
    if start.flags != 0 {
        bail!("calc does not support items with meta-crafts; use `sim`");
    }
    if cond.uses_stat_sum() {
        bail!("calc does not support `stat` (summed) conditions yet; use `sim` or per-mod `values`");
    }
    let exact = |p: f64| CalcResult { probability: p, approximate: false, notes: vec![], atoms: 0, memo_states: 0 };
    let as_f = |b: bool| if b { 1.0 } else { 0.0 };

    // Walk the orb's steps (see `currency::Step`): clears and rarity changes act on
    // `base`; the fill / add step becomes the distribution of mods added below.
    let mut base = *start;
    let dist = |d: &[(u8, u32)], existing: usize| -> Vec<(u8, f64)> {
        let total: u32 = d.iter().map(|x| x.1).sum();
        d.iter().map(|&(n, w)| ((n as usize).saturating_sub(existing) as u8, w as f64 / total as f64)).collect()
    };
    let mut adds: Option<Vec<(u8, f64)>> = None;
    for &step in cur.spec().steps {
        match step {
            Step::Clear => base.clear_unfractured(pool),
            Step::SetRarity(r) => base.rarity = r,
            Step::NormalIfEmpty => {
                if base.is_empty() {
                    base.rarity = Rarity::Normal;
                }
            }
            Step::Fill(t) => adds = Some(dist(currency::mod_count(pool, t), base.len())),
            Step::AddOne { .. } => adds = Some(vec![(1, 1.0)]),
            Step::RemoveOne => {
                // Exact: each removable mod is equally likely to go.
                let idx: Vec<usize> = (0..base.len()).filter(|&i| !base.mods()[i].fractured).collect();
                let hits: f64 = idx
                    .iter()
                    .map(|&i| {
                        let mut it = base;
                        it.remove_at(i, pool);
                        as_f(cond.eval(pool, &it))
                    })
                    .sum();
                return Ok(exact(hits / idx.len() as f64));
            }
            Step::RerollValues => bail!("calc does not support rerolling values ({cur}) yet; use `sim`"),
            Step::Dominate => bail!("calc does not support {cur} yet; use `sim`"),
        }
    }
    // No mods added (e.g. scouring): the result is certain.
    let Some(adds) = adds else {
        return Ok(exact(as_f(cond.eval(pool, &base))));
    };

    let mut notes = Vec::new();
    let mut approximate = false;
    let mut matchers: Vec<&Matcher> = Vec::new();
    cond.visit_matchers(&mut |m| matchers.push(m));

    let n = pool.mods.len();
    let weights = pool.weights(base.mask);
    let eligible: Vec<bool> = (0..n).map(|i| weights[i] > 0 && !pool.mods[i].blocked_by(&base.groups)).collect();
    let relevant: Vec<bool> = (0..n).map(|i| matchers.iter().any(|m| m.ok[i])).collect();
    if (0..n).any(|i| eligible[i] && pool.mods[i].adds != 0) {
        approximate = true;
        notes.push(
            "some mods add tags (e.g. has_attack_mod) that re-weight later picks; calc uses the \
             starting item's weights"
                .into(),
        );
    }

    let mut rel_groups = GroupSet::default();
    for i in 0..n {
        if eligible[i] && relevant[i] {
            for &g in pool.mods[i].groups() {
                rel_groups.insert(g);
            }
        }
    }

    // (affix, groups, weight, representative)
    let mut raw_atoms: Vec<(Affix, Vec<u16>, f64, RolledMod)> = Vec::new();
    for i in 0..n {
        if !(eligible[i] && relevant[i]) {
            continue;
        }
        let pm = &pool.mods[i];
        let mut cuts: Vec<Vec<i32>> = vec![Vec::new(); pm.stats().len()];
        for m in &matchers {
            if !m.ok[i] {
                continue;
            }
            for (stat, r) in &m.values {
                if let Some(s) = pm.stat_slot(*stat) {
                    if let Some(lo) = r.min {
                        cuts[s].push(lo.ceil() as i32);
                    }
                    if let Some(hi) = r.max {
                        cuts[s].push(hi.floor() as i32 + 1);
                    }
                }
            }
        }
        let per_slot: Vec<Vec<(i32, f64)>> =
            pm.stats().iter().zip(&cuts).map(|(s, c)| intervals(s.min, s.max, c)).collect();
        // Cartesian product over stat slots.
        let mut combos: Vec<([i32; MAX_STATS], f64)> = vec![([0; MAX_STATS], 1.0)];
        for (slot, ivs) in per_slot.iter().enumerate() {
            let mut next = Vec::with_capacity(combos.len() * ivs.len());
            for (vals, p) in &combos {
                for &(rep, frac) in ivs {
                    let mut v = *vals;
                    v[slot] = rep;
                    next.push((v, p * frac));
                }
            }
            combos = next;
        }
        for (values, frac) in combos {
            let rep = RolledMod { pm: i as u16, fractured: false, values };
            raw_atoms.push((pm.affix, pm.groups().to_vec(), weights[i] as f64 * frac, rep));
        }
    }

    let mut linked: BTreeMap<(Affix, Vec<u16>), (f64, u16)> = BTreeMap::new();
    let mut other: [BTreeMap<Vec<u16>, f64>; 2] = [BTreeMap::new(), BTreeMap::new()];
    let mut other_rep: [Option<u16>; 2] = [None, None];
    for i in 0..n {
        if !eligible[i] || relevant[i] {
            continue;
        }
        let pm = &pool.mods[i];
        let key = pm.groups().to_vec();
        if pm.blocked_by(&rel_groups) {
            linked.entry((pm.affix, key)).or_insert((0.0, i as u16)).0 += weights[i] as f64;
        } else {
            let side = (pm.affix == Affix::Suffix) as usize;
            *other[side].entry(key).or_insert(0.0) += weights[i] as f64;
            other_rep[side].get_or_insert(i as u16);
        }
    }
    for ((affix, groups), (w, rep_pm)) in linked {
        let rep = RolledMod { pm: rep_pm, fractured: false, values: [0; MAX_STATS] };
        raw_atoms.push((affix, groups, w, rep));
    }
    if raw_atoms.len() > 128 {
        bail!(
            "condition touches too many distinct mods/value ranges ({}) for exact calc; narrow it or use `sim`",
            raw_atoms.len()
        );
    }

    let atoms: Vec<Atom> = raw_atoms
        .iter()
        .map(|(affix, groups, w, rep)| {
            let mut conflicts = 0u128;
            for (j, (_, g2, _, _)) in raw_atoms.iter().enumerate() {
                if groups.iter().any(|g| g2.contains(g)) {
                    conflicts |= 1u128 << j;
                }
            }
            Atom { affix: *affix, weight: *w, rep: *rep, conflicts }
        })
        .collect();

    let mut buckets = [Bucket::default(); 2];
    for side in 0..2 {
        let total: f64 = other[side].values().sum();
        let sq: f64 = other[side].values().map(|w| w * w).sum();
        buckets[side] = Bucket {
            weight: total,
            removal: if total > 0.0 { sq / total } else { 0.0 },
            sets: other[side].len() as u32,
            rep: other_rep[side].map(|pm| RolledMod { pm, fractured: false, values: [0; MAX_STATS] }),
        };
    }

    let prefix_mask = atoms
        .iter()
        .enumerate()
        .filter(|(_, a)| a.affix == Affix::Prefix)
        .fold(0u128, |m, (j, _)| m | 1u128 << j);
    let mut solver = Solver {
        pool,
        base: &base,
        cond,
        atoms: &atoms,
        buckets,
        prefix_mask,
        memo: HashMap::new(),
        used_bucket_approx: false,
    };
    let mut p = 0.0;
    for &(k, prob) in &adds {
        p += prob * solver.f(0, 0, 0, k);
    }
    if solver.used_bucket_approx {
        approximate = true;
        notes.push(
            "unrelated mods are pooled per affix; repeated picks from that pool remove their average weight".into(),
        );
    }
    Ok(CalcResult { probability: p, approximate, notes, atoms: atoms.len(), memo_states: solver.memo.len() })
}

/// Split the uniform integer range `lo..=hi` at `cuts` (a cut `c` starts a new
/// interval at `c`). Returns (representative value, probability) per interval.
fn intervals(lo: i32, hi: i32, cuts: &[i32]) -> Vec<(i32, f64)> {
    let mut c: Vec<i32> = cuts.iter().copied().filter(|&x| x > lo && x <= hi).collect();
    c.sort_unstable();
    c.dedup();
    let total = (hi - lo + 1) as f64;
    let mut out = Vec::with_capacity(c.len() + 1);
    let mut start = lo;
    for x in c {
        out.push((start, (x - start) as f64 / total));
        start = x;
    }
    out.push((start, (hi - start + 1) as f64 / total));
    out
}

struct Solver<'a> {
    pool: &'a Pool,
    base: &'a Item,
    cond: &'a CCond,
    atoms: &'a [Atom],
    buckets: [Bucket; 2],
    prefix_mask: u128,
    memo: HashMap<(u128, u8, u8, u8), f64>,
    used_bucket_approx: bool,
}

impl Solver<'_> {
    fn f(&mut self, picked: u128, op: u8, os: u8, rem: u8) -> f64 {
        if rem == 0 {
            return self.leaf(picked, op, os);
        }
        let key = (picked, op, os, rem);
        if let Some(&v) = self.memo.get(&key) {
            return v;
        }
        let np = self.base.n_prefix as u32 + (picked & self.prefix_mask).count_ones() + op as u32;
        let ns = self.base.n_suffix as u32 + (picked & !self.prefix_mask).count_ones() + os as u32;
        let open_p = np < self.base.max_prefix(self.pool) as u32;
        let open_s = ns < self.base.max_suffix(self.pool) as u32;

        // (weight, next picked, next op, next os)
        let mut opts: Vec<(f64, u128, u8, u8)> = Vec::new();
        for (j, a) in self.atoms.iter().enumerate() {
            let open = if a.affix == Affix::Prefix { open_p } else { open_s };
            if open && picked & a.conflicts == 0 && a.weight > 0.0 {
                opts.push((a.weight, picked | 1u128 << j, op, os));
            }
        }
        for side in 0..2 {
            let (open, k) = if side == 0 { (open_p, op) } else { (open_s, os) };
            let b = self.buckets[side];
            if open && (k as u32) < b.sets {
                let w = (b.weight - k as f64 * b.removal).max(0.0);
                if w > 0.0 {
                    if k > 0 {
                        self.used_bucket_approx = true;
                    }
                    if side == 0 {
                        opts.push((w, picked, op + 1, os));
                    } else {
                        opts.push((w, picked, op, os + 1));
                    }
                }
            }
        }
        let total: f64 = opts.iter().map(|o| o.0).sum();
        let v = if total <= 0.0 {
            self.leaf(picked, op, os)
        } else {
            let mut acc = 0.0;
            for (w, p2, op2, os2) in opts {
                acc += w / total * self.f(p2, op2, os2, rem - 1);
            }
            acc
        };
        self.memo.insert(key, v);
        v
    }

    fn leaf(&self, picked: u128, op: u8, os: u8) -> f64 {
        let mut it = *self.base;
        let mut bits = picked;
        while bits != 0 {
            let j = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            it.push(self.pool, self.atoms[j].rep);
        }
        for _ in 0..op {
            it.push(self.pool, self.buckets[0].rep.expect("prefix bucket rep"));
        }
        for _ in 0..os {
            it.push(self.pool, self.buckets[1].rep.expect("suffix bucket rep"));
        }
        if self.cond.eval(self.pool, &it) {
            1.0
        } else {
            0.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::intervals;

    #[test]
    fn interval_split() {
        // 100..=114 with threshold >= 110 -> [100..109] p=10/15, [110..114] p=5/15
        let v = intervals(100, 114, &[110]);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].0, 100);
        assert!((v[0].1 - 10.0 / 15.0).abs() < 1e-12);
        assert_eq!(v[1].0, 110);
        assert!((v[1].1 - 5.0 / 15.0).abs() < 1e-12);
        // cuts outside the range are ignored
        assert_eq!(intervals(1, 5, &[0, 6, 1]).len(), 1);
    }
}
