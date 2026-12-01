//! Exact expected values for a whole strategy, by absorbing Markov chain
//! analysis instead of simulation.
//!
//! A chain node is (strategy state, item class). Item classes lump mods the
//! same way `calc` does:
//! * mods matched by any condition in the strategy ("relevant") are tracked
//!   individually, split into value bins where conditions have thresholds;
//! * irrelevant mods sharing a mod group with a relevant one are lumped per
//!   group set (exact);
//! * all other mods are counted per affix ("other prefix/suffix"); repeated
//!   picks from that pool remove its average weight (the only approximation).
//!
//! States whose first action discards the item's mods (alteration, chaos,
//! scouring) depend only on the item's rarity, so they collapse to one node
//! each. Expected visits come from one dense LU solve of (I - Qᵀ) v = e_start.

use crate::cond::Matcher;
use crate::action::{self, Action, Harvest, N_ACTIONS};
use crate::currency::{self, Currency, Step};
use crate::item::{Item, Rarity, RolledMod};
use crate::pool::{GroupSet, MAX_STATS};
use crate::strategy::{CState, RunEnd, Strategy, RESTART};
use anyhow::{bail, Result};
use craft_data::Affix;
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};

/// Largest chain we solve (dense LU is O(n³)).
pub const MAX_NODES: usize = 3000;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Class {
    rarity: Rarity,
    atoms: u128,
    op: u8,
    os: u8,
}

/// How harvest crafts change pick weights.
enum Mode {
    Normal,
    /// Only mods with this harvest tag (index into `HARVEST_TAGS`).
    OnlyTag(usize),
}

struct Atom {
    affix: Affix,
    weight: f64,
    rep: RolledMod,
    conflicts: u128,
    /// For relevant mods: the pool mod and this atom's value bin.
    pm: Option<u16>,
    ranges: [(i32, i32); MAX_STATS],
    /// Share of the mod's value range covered by this bin.
    frac: f64,
    /// Atoms that are value bins of the same pool mod (including this one).
    siblings: u128,
    /// For linked atoms: the (affix, groups) key.
    key: Option<(Affix, Vec<u16>)>,
    /// Weight of member mods carrying each harvest tag (for typed harvest crafts).
    w_tag: [f64; 16],
}

#[derive(Default, Clone)]
struct Bucket {
    weight: f64,
    removal: f64,
    sets: u32,
    rep: Option<RolledMod>,
    w_tag: [f64; 16],
}

#[derive(Clone, Debug)]
pub struct EvReport {
    /// Chain size.
    pub nodes: usize,
    pub approximate: bool,
    pub notes: Vec<String>,
    /// Probability of each way a run can end.
    pub ends: Vec<(RunEnd, f64)>,
    /// Expected currency used per run.
    pub used: [f64; N_ACTIONS],
    pub steps: f64,
    pub restarts: f64,
    /// Expected times each transition fires per run (indexed like `Strategy::edge_layout`).
    pub edges: Vec<f64>,
}

impl EvReport {
    /// Expected cost per run: priced currency plus bases used (or the number of
    /// currency items used when the strategy has no prices), like `Strategy::cost`.
    pub fn cost_per_run(&self, s: &Strategy) -> f64 {
        if s.has_prices {
            let spent: f64 = self.used.iter().zip(&s.prices).map(|(u, p)| u * p).sum();
            spent + s.base_cost * (1.0 + self.restarts)
        } else {
            self.used.iter().sum()
        }
    }

    pub fn prob(&self, end: &RunEnd) -> f64 {
        self.ends.iter().find(|(e, _)| e == end).map_or(0.0, |x| x.1)
    }
}

/// Split the uniform integer range lo..=hi at `cuts`; returns (lo, hi, fraction) bins.
fn bins(lo: i32, hi: i32, cuts: &[i32]) -> Vec<(i32, i32, f64)> {
    let mut c: Vec<i32> = cuts.iter().copied().filter(|&x| x > lo && x <= hi).collect();
    c.sort_unstable();
    c.dedup();
    let total = (hi - lo + 1) as f64;
    let mut out = Vec::new();
    let mut start = lo;
    for x in c {
        out.push((start, x - 1, (x - start) as f64 / total));
        start = x;
    }
    out.push((start, hi, (hi - start + 1) as f64 / total));
    out
}

struct Model<'a> {
    s: &'a Strategy,
    /// Starting item's fractured mods: never change.
    base: Item,
    atoms: Vec<Atom>,
    buckets: [Bucket; 2],
    prefix_mask: u128,
    used_bucket_approx: Cell<bool>,
}

impl<'a> Model<'a> {
    fn new(s: &'a Strategy, notes: &mut Vec<String>) -> Result<(Model<'a>, bool)> {
        let pool = &s.pool;
        let mut matchers: Vec<&Matcher> = Vec::new();
        for st in &s.states {
            if let CState::Act { transitions, .. } = st {
                for t in transitions {
                    if let Some(c) = &t.cond {
                        if c.uses_stat_sum() {
                            bail!("EV does not support summed-stat (\"Total of a stat\") conditions yet; use Run simulation");
                        }
                        c.visit_matchers(&mut |m| matchers.push(m));
                    }
                }
            }
        }

        let mut base = s.start_item;
        base.clear_unfractured(pool);
        let n = pool.mods.len();
        let weights = pool.weights(base.mask);
        let eligible: Vec<bool> = (0..n).map(|i| weights[i] > 0 && !pool.mods[i].blocked_by(&base.groups)).collect();
        // Resistance swaps act on specific mod types: track those mods individually too.
        let mut swap_types: Vec<&str> = Vec::new();
        for st in &s.states {
            if let CState::Act { actions, .. } = st {
                for a in actions {
                    if let Action::Harvest(Harvest::Resist(from, to)) = a {
                        swap_types.push(from.resist_type());
                        swap_types.push(to.resist_type());
                    }
                }
            }
        }
        let relevant: Vec<bool> = (0..n)
            .map(|i| matchers.iter().any(|m| m.ok[i]) || swap_types.contains(&pool.mod_type_name(i as u16)))
            .collect();
        let tag_weights = |i: usize, w: f64| -> [f64; 16] {
            let mut t = [0.0; 16];
            for (b, x) in t.iter_mut().enumerate() {
                if pool.mods[i].htags & (1 << b) != 0 {
                    *x = w;
                }
            }
            t
        };
        let mut approximate = false;
        if (0..n).any(|i| eligible[i] && pool.mods[i].adds != 0) {
            approximate = true;
            notes.push("some mods add tags (e.g. has_attack_mod) that re-weight later picks; EV uses the starting weights".into());
        }

        let mut rel_groups = GroupSet::default();
        for i in 0..n {
            if eligible[i] && relevant[i] {
                for &g in pool.mods[i].groups() {
                    rel_groups.insert(g);
                }
            }
        }

        let mut atoms: Vec<Atom> = Vec::new();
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
            // Cartesian product of per-stat bins.
            let mut combos: Vec<([(i32, i32); MAX_STATS], f64)> = vec![([(0, 0); MAX_STATS], 1.0)];
            for (slot, st) in pm.stats().iter().enumerate() {
                let bs = bins(st.min, st.max, &cuts[slot]);
                let mut next = Vec::new();
                for (r, p) in &combos {
                    for &(lo, hi, f) in &bs {
                        let mut r2 = *r;
                        r2[slot] = (lo, hi);
                        next.push((r2, p * f));
                    }
                }
                combos = next;
            }
            let first = atoms.len();
            for (ranges, frac) in combos {
                let mut values = [0i32; MAX_STATS];
                for k in 0..MAX_STATS {
                    values[k] = ranges[k].0;
                }
                let w = weights[i] as f64 * frac;
                atoms.push(Atom {
                    affix: pm.affix,
                    weight: w,
                    rep: RolledMod { pm: i as u16, fractured: false, values },
                    conflicts: 0,
                    pm: Some(i as u16),
                    ranges,
                    frac,
                    siblings: 0,
                    key: None,
                    w_tag: tag_weights(i, w),
                });
            }
            let sib = (first..atoms.len()).fold(0u128, |m, j| if j < 128 { m | 1u128 << j } else { m });
            for a in &mut atoms[first..] {
                a.siblings = sib;
            }
        }

        // (weight, representative, per-tag weights, per-type weights)
        type Lump = (f64, u16, [f64; 16]);
        let mut linked: BTreeMap<(Affix, Vec<u16>), Lump> = BTreeMap::new();
        let mut other: [BTreeMap<Vec<u16>, f64>; 2] = [BTreeMap::new(), BTreeMap::new()];
        let mut other_rep: [Option<u16>; 2] = [None, None];
        let mut other_tag = [[0.0f64; 16]; 2];
        for i in 0..n {
            if !eligible[i] || relevant[i] {
                continue;
            }
            let pm = &pool.mods[i];
            let key = pm.groups().to_vec();
            let w = weights[i] as f64;
            let tw = tag_weights(i, w);
            if pm.blocked_by(&rel_groups) {
                let e = linked.entry((pm.affix, key)).or_insert((0.0, i as u16, [0.0; 16]));
                e.0 += w;
                for (acc, x) in e.2.iter_mut().zip(tw) {
                    *acc += x;
                }
            } else {
                let side = (pm.affix == Affix::Suffix) as usize;
                *other[side].entry(key).or_insert(0.0) += w;
                other_rep[side].get_or_insert(i as u16);
                for b in 0..16 {
                    other_tag[side][b] += tw[b];
                }
            }
        }
        for ((affix, groups), (w, rep_pm, w_tag)) in linked {
            atoms.push(Atom {
                affix,
                weight: w,
                rep: RolledMod { pm: rep_pm, fractured: false, values: [0; MAX_STATS] },
                conflicts: 0,
                pm: None,
                ranges: [(0, 0); MAX_STATS],
                frac: 1.0,
                siblings: 0,
                key: Some((affix, groups)),
                w_tag,
            });
        }
        if atoms.len() > 128 {
            bail!(
                "the strategy's conditions touch too many distinct mods/value ranges ({}) for EV; use Run simulation",
                atoms.len()
            );
        }
        let groups_of = |a: &Atom| -> Vec<u16> {
            match (&a.key, a.pm) {
                (Some((_, g)), _) => g.clone(),
                (None, Some(pm)) => pool.mods[pm as usize].groups().to_vec(),
                _ => Vec::new(),
            }
        };
        let all_groups: Vec<Vec<u16>> = atoms.iter().map(groups_of).collect();
        for j in 0..atoms.len() {
            let mut c = 0u128;
            for (k, g2) in all_groups.iter().enumerate() {
                if all_groups[j].iter().any(|g| g2.contains(g)) {
                    c |= 1u128 << k;
                }
            }
            atoms[j].conflicts = c;
        }
        let mut buckets: [Bucket; 2] = Default::default();
        for side in 0..2 {
            let total: f64 = other[side].values().sum();
            let sq: f64 = other[side].values().map(|w| w * w).sum();
            buckets[side] = Bucket {
                weight: total,
                removal: if total > 0.0 { sq / total } else { 0.0 },
                sets: other[side].len() as u32,
                rep: other_rep[side].map(|pm| RolledMod { pm, fractured: false, values: [0; MAX_STATS] }),
                w_tag: other_tag[side],
            };
        }
        let prefix_mask =
            atoms.iter().enumerate().filter(|(_, a)| a.affix == Affix::Prefix).fold(0u128, |m, (j, _)| m | 1u128 << j);
        Ok((Model { s, base, atoms, buckets, prefix_mask, used_bucket_approx: Cell::new(false) }, approximate))
    }

    fn caps(&self, r: Rarity) -> (u32, u32) {
        match r {
            Rarity::Normal => (0, 0),
            Rarity::Magic => (self.s.pool.magic_max_prefix as u32, self.s.pool.magic_max_suffix as u32),
            Rarity::Rare => (self.s.pool.max_prefix as u32, self.s.pool.max_suffix as u32),
        }
    }

    fn len(&self, c: &Class) -> usize {
        self.base.len() + c.atoms.count_ones() as usize + c.op as usize + c.os as usize
    }

    fn materialize(&self, c: &Class) -> Item {
        let pool = &self.s.pool;
        let mut it = self.base;
        it.rarity = c.rarity;
        let mut bits = c.atoms;
        while bits != 0 {
            let j = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            it.push(pool, self.atoms[j].rep);
        }
        for _ in 0..c.op {
            it.push(pool, self.buckets[0].rep.expect("prefix bucket"));
        }
        for _ in 0..c.os {
            it.push(pool, self.buckets[1].rep.expect("suffix bucket"));
        }
        it
    }

    /// The class of a concrete item (used for the starting item).
    fn classify(&self, item: &Item) -> Result<Class> {
        let pool = &self.s.pool;
        let mut c = Class { rarity: item.rarity, atoms: 0, op: 0, os: 0 };
        'mods: for m in item.mods().iter().filter(|m| !m.fractured) {
            for (j, a) in self.atoms.iter().enumerate() {
                if a.pm == Some(m.pm) {
                    let n = pool.mods[m.pm as usize].stats().len();
                    if (0..n).all(|k| a.ranges[k].0 <= m.values[k] && m.values[k] <= a.ranges[k].1) {
                        c.atoms |= 1u128 << j;
                        continue 'mods;
                    }
                }
            }
            let pm = &pool.mods[m.pm as usize];
            let name = format!("{} T{}", pool.mod_type_name(m.pm), pm.tier);
            if self.atoms.iter().any(|a| a.pm == Some(m.pm)) {
                // A tracked mod whose values fall outside every tracked range.
                bail!("EV can't place the starting mod '{name}': its values are outside the mod's ranges");
            }
            let key = (pm.affix, pm.groups().to_vec());
            if let Some(j) = self.atoms.iter().position(|a| a.key.as_ref() == Some(&key)) {
                c.atoms |= 1u128 << j;
                continue;
            }
            // Unrelated mods are pooled per side; that only works for mods currency can
            // roll (the pool's representative stands in for them).
            let side = (pm.affix != Affix::Prefix) as usize;
            if !pm.rollable || self.buckets[side].rep.is_none() {
                bail!(
                    "EV can't model the starting mod '{name}' (it can't roll from currency on this item). \
                     Mark it fractured, or use Run simulation"
                );
            }
            if side == 0 {
                c.op += 1;
            } else {
                c.os += 1;
            }
        }
        Ok(c)
    }

    /// Weight of something with total `w` and per-tag weights `tags`, under a pick mode.
    fn mode_weight(w: f64, tags: &[f64; 16], mode: &Mode) -> f64 {
        match mode {
            Mode::Normal => w,
            Mode::OnlyTag(t) => tags[*t],
        }
    }

    /// All ways to add one mod: (resulting class, probability). Empty if none can be added.
    fn picks(&self, c: &Class) -> Vec<(Class, f64)> {
        self.picks_with(c, &Mode::Normal)
    }

    /// As `picks`, with harvest weight changes.
    fn picks_with(&self, c: &Class, mode: &Mode) -> Vec<(Class, f64)> {
        let (cp, cs) = self.caps(c.rarity);
        let np = self.base.n_prefix as u32 + (c.atoms & self.prefix_mask).count_ones() + c.op as u32;
        let ns = self.base.n_suffix as u32 + (c.atoms & !self.prefix_mask).count_ones() + c.os as u32;
        let (open_p, open_s) = (np < cp, ns < cs);
        let mut opts: Vec<(f64, Class)> = Vec::new();
        for (j, a) in self.atoms.iter().enumerate() {
            let open = if a.affix == Affix::Prefix { open_p } else { open_s };
            let w = Self::mode_weight(a.weight, &a.w_tag, mode);
            if open && c.atoms & a.conflicts == 0 && w > 0.0 {
                opts.push((w, Class { atoms: c.atoms | 1u128 << j, ..*c }));
            }
        }
        for side in 0..2 {
            let (open, k) = if side == 0 { (open_p, c.op) } else { (open_s, c.os) };
            let b = &self.buckets[side];
            if open && (k as u32) < b.sets {
                // Removal of earlier picks is approximated (average group weight), scaled to the mode.
                let full = Self::mode_weight(b.weight, &b.w_tag, mode);
                let scale = if b.weight > 0.0 { full / b.weight } else { 0.0 };
                if !matches!(mode, Mode::Normal) && full > 0.0 {
                    self.used_bucket_approx.set(true);
                }
                let w = (full - k as f64 * b.removal * scale).max(0.0);
                if w > 0.0 {
                    if k > 0 {
                        self.used_bucket_approx.set(true);
                    }
                    let mut c2 = *c;
                    if side == 0 {
                        c2.op += 1;
                    } else {
                        c2.os += 1;
                    }
                    opts.push((w, c2));
                }
            }
        }
        let total: f64 = opts.iter().map(|o| o.0).sum();
        if total <= 0.0 {
            return Vec::new();
        }
        opts.into_iter().map(|(w, c2)| (c2, w / total)).collect()
    }

    /// Roll a target mod count from `dist` and add mods to `c0` until reached.
    fn fill(&self, c0: Class, dist: &[(u8, u32)]) -> Vec<(Class, f64)> {
        self.fill_with(vec![(c0, 1.0)], dist, &Mode::Normal)
    }

    /// `fill` starting from a distribution of classes, picking under `mode`.
    /// The target count is relative to the size of each starting class.
    fn fill_with(&self, start: Vec<(Class, f64)>, dist: &[(u8, u32)], mode: &Mode) -> Vec<(Class, f64)> {
        let mut out: HashMap<Class, f64> = HashMap::new();
        // Group starting classes by size: the number of picks depends on it.
        let mut by_len: BTreeMap<usize, Vec<(Class, f64)>> = BTreeMap::new();
        for (c, p) in start {
            by_len.entry(self.len(&c)).or_default().push((c, p));
        }
        for (existing, group) in by_len {
            for (c, p) in self.fill_from(group, existing, dist, mode) {
                *out.entry(c).or_insert(0.0) += p;
            }
        }
        out.into_iter().collect()
    }

    fn fill_from(&self, start: Vec<(Class, f64)>, existing: usize, dist: &[(u8, u32)], mode: &Mode) -> Vec<(Class, f64)> {
        let total: u32 = dist.iter().map(|x| x.1).sum();
        let max_add = dist.iter().map(|&(n, _)| (n as usize).saturating_sub(existing)).max().unwrap_or(0);
        let mut first: HashMap<Class, f64> = HashMap::new();
        for (c, p) in start {
            *first.entry(c).or_insert(0.0) += p;
        }
        let mut layers: Vec<HashMap<Class, f64>> = vec![first];
        for _ in 0..max_add {
            let mut next: HashMap<Class, f64> = HashMap::new();
            for (c, p) in layers.last().unwrap() {
                let ps = self.picks_with(c, mode);
                if ps.is_empty() {
                    *next.entry(*c).or_insert(0.0) += p;
                } else {
                    for (c2, q) in ps {
                        *next.entry(c2).or_insert(0.0) += p * q;
                    }
                }
            }
            layers.push(next);
        }
        let mut out: HashMap<Class, f64> = HashMap::new();
        for &(n, w) in dist {
            let k = (n as usize).saturating_sub(existing);
            for (c, p) in &layers[k] {
                *out.entry(*c).or_insert(0.0) += p * w as f64 / total as f64;
            }
        }
        out.into_iter().collect()
    }

    fn cleared(&self, rarity: Rarity) -> Class {
        Class { rarity, atoms: 0, op: 0, os: 0 }
    }

    /// Apply any action (orb or harvest craft) to a class.
    fn apply_action(&self, a: Action, c: Class) -> std::result::Result<Vec<(Class, f64)>, &'static str> {
        let h = match a {
            Action::Orb(orb) => return self.apply(orb, c),
            Action::Harvest(h) => h,
            Action::Bench(_) | Action::RemoveCrafted | Action::Essence(_) | Action::Fossil(_) => {
                unreachable!("rejected before analysis")
            }
        };
        let pool = &self.s.pool;
        action::check(a, pool, &self.materialize(&c))?;
        let rare = pool.rare_mod_count();
        Ok(match h {
            // Clear, make rare, one mod of the type, then a normal rare mod count.
            Harvest::Reforge(t) => {
                let first = self.picks_with(&self.cleared(Rarity::Rare), &Mode::OnlyTag(t as usize));
                if first.is_empty() {
                    return Err("no mod of that type can roll on this item");
                }
                self.fill_with(first, rare, &Mode::Normal)
            }
            // Add a mod of the type, then remove one of the mods the item had before.
            Harvest::Augment(t) => {
                if !pool.influences.is_empty() {
                    return Err("augment needs a non-influenced item");
                }
                let added = self.picks_with(&c, &Mode::OnlyTag(t as usize));
                if added.is_empty() {
                    return Err("no room for a mod of that type");
                }
                let k = (c.atoms.count_ones() + c.op as u32 + c.os as u32) as f64;
                if k == 0.0 {
                    return Err("no other mod to remove");
                }
                let mut out: HashMap<Class, f64> = HashMap::new();
                for (c2, p) in added {
                    let mut bits = c.atoms;
                    while bits != 0 {
                        let j = bits.trailing_zeros();
                        bits &= bits - 1;
                        *out.entry(Class { atoms: c2.atoms & !(1u128 << j), ..c2 }).or_insert(0.0) += p / k;
                    }
                    if c.op > 0 {
                        *out.entry(Class { op: c2.op - 1, ..c2 }).or_insert(0.0) += p * c.op as f64 / k;
                    }
                    if c.os > 0 {
                        *out.entry(Class { os: c2.os - 1, ..c2 }).or_insert(0.0) += p * c.os as f64 / k;
                    }
                }
                out.into_iter().collect()
            }
            // Change one source-element resistance mod into the same tier of the target element.
            Harvest::Resist(from, to) => {
                let mut cands: Vec<(usize, u16)> = Vec::new();
                let mut bits = c.atoms;
                while bits != 0 {
                    let j = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let Some(pm) = self.atoms[j].pm else { continue };
                    if pool.mod_type_name(pm) != from.resist_type() {
                        continue;
                    }
                    let Some(target) = action::resist_target(pool, pm, to) else { continue };
                    // Skip if the converted mod would conflict with the item's other mods.
                    let others = self.materialize(&Class { atoms: c.atoms & !(1u128 << j), ..c });
                    if !pool.mods[target as usize].blocked_by(&others.groups) {
                        cands.push((j, target));
                    }
                }
                if cands.is_empty() {
                    return Err("no resistance mod of that element can be changed");
                }
                let mut out: HashMap<Class, f64> = HashMap::new();
                for &(j, target) in &cands {
                    let base = c.atoms & !(1u128 << j);
                    // The new mod rolls fresh values: spread over the target's value bins.
                    for (k, a) in self.atoms.iter().enumerate() {
                        if a.pm == Some(target) {
                            let cl = Class { atoms: base | 1u128 << k, ..c };
                            *out.entry(cl).or_insert(0.0) += a.frac / cands.len() as f64;
                        }
                    }
                }
                if out.is_empty() {
                    return Err("the target resistance cannot roll on this item");
                }
                out.into_iter().collect()
            }
            Harvest::ReforgePlus(_)
            | Harvest::MoreLikely
            | Harvest::LessLikely
            | Harvest::KeepPrefixes
            | Harvest::KeepSuffixes
            | Harvest::HighTier(_) => unreachable!("rejected before analysis"),
        })
    }

    fn apply(&self, cur: Currency, c: Class) -> std::result::Result<Vec<(Class, f64)>, &'static str> {
        currency::check(cur, &self.s.pool, &self.materialize(&c))?;
        // Run the orb's steps over the distribution of classes (see `currency::Step`).
        let mut dist = vec![(c, 1.0)];
        for &step in cur.spec().steps {
            let mut next = Vec::new();
            for (cl, p) in dist {
                for (c2, q) in self.step(step, cl)? {
                    next.push((c2, p * q));
                }
            }
            dist = next;
        }
        Ok(dist)
    }

    /// One orb step on a class: the resulting classes with their probabilities.
    fn step(&self, step: Step, c: Class) -> std::result::Result<Vec<(Class, f64)>, &'static str> {
        Ok(match step {
            Step::Dominate => return Err("EV doesn't model Orb of Dominance yet"),
            Step::Clear => vec![(self.cleared(c.rarity), 1.0)],
            Step::SetRarity(r) => vec![(Class { rarity: r, ..c }, 1.0)],
            Step::Fill(t) => self.fill(c, currency::mod_count(&self.s.pool, t)),
            Step::AddOne { required } => {
                let p = self.picks(&c);
                match (p.is_empty(), required) {
                    (true, true) => return Err("no eligible mod to add"),
                    (true, false) => vec![(c, 1.0)],
                    _ => p,
                }
            }
            Step::NormalIfEmpty => {
                let empty = c.atoms == 0 && c.op == 0 && c.os == 0 && self.base.is_empty();
                vec![(if empty { Class { rarity: Rarity::Normal, ..c } } else { c }, 1.0)]
            }
            Step::RemoveOne => {
                let k = (c.atoms.count_ones() + c.op as u32 + c.os as u32) as f64;
                let mut out = Vec::new();
                let mut bits = c.atoms;
                while bits != 0 {
                    let j = bits.trailing_zeros();
                    bits &= bits - 1;
                    out.push((Class { atoms: c.atoms & !(1u128 << j), ..c }, 1.0 / k));
                }
                if c.op > 0 {
                    out.push((Class { op: c.op - 1, ..c }, c.op as f64 / k));
                }
                if c.os > 0 {
                    out.push((Class { os: c.os - 1, ..c }, c.os as f64 / k));
                }
                out
            }
            Step::RerollValues => {
                // Each present relevant mod re-rolls into one of its value bins.
                let mut out = vec![(c, 1.0)];
                let mut bits = c.atoms;
                while bits != 0 {
                    let j = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let sib = self.atoms[j].siblings;
                    if sib.count_ones() <= 1 {
                        continue;
                    }
                    let mut next = Vec::new();
                    for (cc, p) in &out {
                        let mut sb = sib;
                        while sb != 0 {
                            let k = sb.trailing_zeros() as usize;
                            sb &= sb - 1;
                            let atoms = (cc.atoms & !(1u128 << j)) | 1u128 << k;
                            next.push((Class { atoms, ..*cc }, p * self.atoms[k].frac));
                        }
                    }
                    out = next;
                }
                out
            }
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Target {
    Node(usize),
    End(RunEnd),
}

struct NodeData {
    out: Vec<(Target, f64, Option<u16>)>, // (target, prob, route index within the state)
    used: [f64; N_ACTIONS],
    restart_prob: f64,
}

/// Exact expected values for `s`.
pub fn analyze(s: &Strategy) -> Result<EvReport> {
    for st in &s.states {
        if let CState::Act { actions, .. } = st {
            if let Some(a) = actions.iter().find(|a| !ev_supports(**a)) {
                if matches!(a, Action::Bench(_) | Action::RemoveCrafted | Action::Essence(_) | Action::Fossil(_)) {
                    bail!("EV doesn't model the crafting bench, essences or fossils yet. Use Run simulation");
                }
                if let Action::Orb(c) = a {
                    bail!("EV doesn't model {c} yet. Use Run simulation");
                }
                bail!(
                    "EV doesn't support '{}': its odds depend on which unrelated mods the item has, which EV \
                     doesn't track. Use Run simulation",
                    a.label()
                );
            }
        }
    }
    if s.start_item.flags != 0 || s.start_item.n_crafted > 0 {
        bail!("EV doesn't model crafted mods on the starting item yet. Use Run simulation");
    }
    let mut notes = Vec::new();
    let (model, mut approximate) = Model::new(s, &mut notes)?;
    let pool = &s.pool;

    let start_class = model.classify(&s.start_item)?;
    // Reroll actions make the incoming item irrelevant (only rarity matters).
    let canon = |state: u16, c: Class| -> Class {
        if let CState::Act { actions, .. } = &s.states[state as usize] {
            let rerolls = match actions.first() {
                Some(Action::Orb(cur)) => cur.rerolls(),
                Some(Action::Harvest(Harvest::Reforge(_))) => true,
                _ => false,
            };
            if rerolls {
                return Class { rarity: c.rarity, atoms: 0, op: 0, os: 0 };
            }
        }
        c
    };

    let mut index: HashMap<(u16, Class), usize> = HashMap::new();
    let mut nodes: Vec<(u16, Class)> = Vec::new();
    let mut data: Vec<NodeData> = Vec::new();
    let first = (s.start, canon(s.start, start_class));
    index.insert(first, 0);
    nodes.push(first);

    let mut i = 0;
    while i < nodes.len() {
        if nodes.len() > MAX_NODES {
            bail!(
                "this strategy needs more than {MAX_NODES} item states for an exact EV; use Run simulation \
                 (tip: fewer distinct mods/tiers in conditions keeps EV small)"
            );
        }
        let (state, class) = nodes[i];
        let CState::Act { actions, transitions } = &s.states[state as usize] else { unreachable!() };
        let mut used = [0.0; N_ACTIONS];
        let mut out: HashMap<(Target, Option<u16>), f64> = HashMap::new();

        // 1. Apply the state's actions.
        let mut dist: Vec<(Class, f64)> = vec![(class, 1.0)];
        for &cur in actions {
            let mut next: HashMap<Class, f64> = HashMap::new();
            for (c, p) in &dist {
                match model.apply_action(cur, *c) {
                    Ok(d) => {
                        used[cur.index()] += p;
                        for (c2, q) in d {
                            *next.entry(c2).or_insert(0.0) += p * q;
                        }
                    }
                    Err(reason) => {
                        *out.entry((Target::End(RunEnd::ActionFailed { state, currency: cur, reason }), None))
                            .or_insert(0.0) += p;
                    }
                }
            }
            dist = next.into_iter().collect();
        }

        // 2. Route on the result.
        let mut restart_prob = 0.0;
        for (c, p) in dist {
            let item = model.materialize(&c);
            let k = transitions.iter().position(|t| t.cond.as_ref().is_none_or(|cc| cc.eval(pool, &item)));
            let Some(k) = k else {
                *out.entry((Target::End(RunEnd::NoTransition { state }), None)).or_insert(0.0) += p;
                continue;
            };
            let goto = transitions[k].goto;
            let target = if goto == RESTART {
                restart_prob += p;
                let key = (s.start, canon(s.start, start_class));
                Target::Node(*index.entry(key).or_insert_with(|| {
                    nodes.push(key);
                    nodes.len() - 1
                }))
            } else if let CState::Terminal(o) = s.states[goto as usize] {
                Target::End(RunEnd::Outcome(o))
            } else {
                let key = (goto, canon(goto, c));
                Target::Node(*index.entry(key).or_insert_with(|| {
                    nodes.push(key);
                    nodes.len() - 1
                }))
            };
            *out.entry((target, Some(k as u16))).or_insert(0.0) += p;
        }
        data.push(NodeData { out: out.into_iter().map(|((t, k), p)| (t, p, k)).collect(), used, restart_prob });
        i += 1;
    }

    // Solve (I - Qᵀ) v = e_start for expected visits v.
    let n = nodes.len();
    let mut a = vec![0.0f64; n * n];
    for j in 0..n {
        a[j * n + j] = 1.0;
    }
    for (i, d) in data.iter().enumerate() {
        for &(t, p, _) in &d.out {
            if let Target::Node(j) = t {
                a[j * n + i] -= p;
            }
        }
    }
    let mut b = vec![0.0f64; n];
    b[0] = 1.0;
    let v = solve(&mut a, &mut b, n).map_err(|_| {
        anyhow::anyhow!(
            "this strategy can loop forever: some cycle of states never reaches an outcome. \
             Check that every loop has a route out"
        )
    })?;
    if v.iter().any(|x| !x.is_finite() || *x < -1e-9) {
        bail!("EV solve was numerically unstable; use Run simulation");
    }

    let mut ends: HashMap<RunEnd, f64> = HashMap::new();
    let mut edges = vec![0.0; s.n_edges()];
    let mut used = [0.0; N_ACTIONS];
    let (mut steps, mut restarts) = (0.0, 0.0);
    for (i, d) in data.iter().enumerate() {
        let vi = v[i];
        steps += vi;
        restarts += vi * d.restart_prob;
        for (u, x) in used.iter_mut().zip(&d.used) {
            *u += vi * x;
        }
        let off = s.edge_offsets[nodes[i].0 as usize] as usize;
        for &(t, p, k) in &d.out {
            if let Some(k) = k {
                edges[off + k as usize] += vi * p;
            }
            if let Target::End(e) = t {
                *ends.entry(e).or_insert(0.0) += vi * p;
            }
        }
    }
    let total: f64 = ends.values().sum();
    if (total - 1.0).abs() > 1e-6 {
        notes.push(format!("outcome probabilities sum to {total:.6} (numerical error)"));
    }
    if model.used_bucket_approx.get() {
        approximate = true;
        notes.push("unrelated mods are pooled per affix; repeated picks from that pool remove their average weight".into());
    }
    let mut ends: Vec<(RunEnd, f64)> = ends.into_iter().collect();
    ends.sort_by_key(|a| a.0);
    Ok(EvReport { nodes: n, approximate, notes, ends, used, steps, restarts, edges })
}

/// Gaussian elimination with partial pivoting (dense, in place).
fn solve(a: &mut [f64], b: &mut [f64], n: usize) -> std::result::Result<Vec<f64>, ()> {
    for col in 0..n {
        let piv = (col..n).max_by(|&x, &y| a[x * n + col].abs().total_cmp(&a[y * n + col].abs())).unwrap();
        if a[piv * n + col].abs() < 1e-12 {
            return Err(());
        }
        if piv != col {
            for k in 0..n {
                a.swap(piv * n + k, col * n + k);
            }
            b.swap(piv, col);
        }
        let d = a[col * n + col];
        for r in col + 1..n {
            let f = a[r * n + col] / d;
            if f == 0.0 {
                continue;
            }
            for k in col..n {
                a[r * n + k] -= f * a[col * n + k];
            }
            b[r] -= f * b[col];
        }
    }
    let mut x = vec![0.0; n];
    for r in (0..n).rev() {
        let mut s = b[r];
        for k in r + 1..n {
            s -= a[r * n + k] * x[k];
        }
        x[r] = s / a[r * n + r];
    }
    Ok(x)
}


/// Whether EV can model an action exactly enough. Reforge+ and the more/less
/// likely reforges re-weight mods by what the item had, including unrelated mods
/// EV pools together; the other legacy crafts aren't modelled at all.
fn ev_supports(a: Action) -> bool {
    if let Action::Orb(c) = a {
        return !c.spec().steps.contains(&Step::Dominate);
    }
    !matches!(
        a,
        Action::Bench(_) | Action::RemoveCrafted | Action::Essence(_) | Action::Fossil(_) |
        Action::Harvest(
            Harvest::ReforgePlus(_)
                | Harvest::MoreLikely
                | Harvest::LessLikely
                | Harvest::KeepPrefixes
                | Harvest::KeepSuffixes
                | Harvest::HighTier(_)
        )
    )
}

#[cfg(test)]
mod tests {
    use super::solve;

    #[test]
    fn solves_small_system() {
        // 2x + y = 5, x + 3y = 10 -> x = 1, y = 3
        let mut a = vec![2.0, 1.0, 1.0, 3.0];
        let mut b = vec![5.0, 10.0];
        let x = solve(&mut a, &mut b, 2).unwrap();
        assert!((x[0] - 1.0).abs() < 1e-12 && (x[1] - 3.0).abs() < 1e-12);
    }
}
