//! The mod pool for one (base, item level, influences) combination, with
//! precomputed weights for every combination of "dynamic" tags (tags that
//! mods add to an item, e.g. `has_attack_mod`, which change other mods' weights).

use crate::rules::Rules;
use anyhow::{bail, Result};
use craft_data::{Affix, Db, Influence, ModDef};
use std::collections::{HashMap, HashSet};

pub const MAX_STATS: usize = 4;
pub const MAX_MOD_GROUPS: usize = 4;
const GROUP_WORDS: usize = 8;
pub const MAX_GROUPS: usize = GROUP_WORDS * 64;
/// Item tag masks are `u16`.
pub const MAX_DYN_TAGS: usize = 16;
/// Most distinct dynamic-tag combinations an item can reach (rows of the weight tables).
const MAX_MASK_ROWS: usize = 4096;

/// Bitset over pool-local mod group ids.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash, Debug)]
pub struct GroupSet([u64; GROUP_WORDS]);

impl GroupSet {
    #[inline]
    pub fn insert(&mut self, g: u16) {
        self.0[(g >> 6) as usize] |= 1u64 << (g & 63);
    }
    #[inline]
    pub fn contains(&self, g: u16) -> bool {
        (self.0[(g >> 6) as usize] >> (g & 63)) & 1 == 1
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct StatRoll {
    pub stat: u32,
    pub min: i32,
    pub max: i32,
}

#[derive(Clone, Debug)]
pub struct PoolMod {
    /// Index into `Db::mods`.
    pub def: u32,
    /// `Db::types` id: all tiers of a mod share it.
    pub mod_type: u32,
    pub affix: Affix,
    pub level: u32,
    groups: [u16; MAX_MOD_GROUPS],
    n_groups: u8,
    /// 1 = best. Computed among mods of the same type that can spawn on this
    /// base, ignoring item level (so T1 always means the true top tier).
    pub tier: u8,
    pub tier_count: u8,
    /// Dynamic tags this mod adds to the item (bitmask over `Pool::dyn_tags`).
    pub adds: u16,
    /// Harvest crafting types this mod belongs to (bitmask over `HARVEST_TAGS`).
    pub htags: u16,
    /// Rank among tiers of the same type available at this item level (1 = best)
    /// and how many there are; used by high-tier harvest crafts.
    pub avail_rank: u8,
    pub avail_count: u8,
    /// A crafting bench mod (never rolled by currency; weight 0).
    pub crafted: bool,
    /// Rolled by currency at this item level (false for bench/essence-only mods and
    /// mods above the item level that only essences add).
    pub rollable: bool,
    /// On the natural tier ladder, so tier filters apply (false for bench and
    /// essence-only mods).
    pub ladder: bool,
    /// Meta-craft effects of this mod (`meta::*` bits).
    pub meta: u16,
    /// Spawns only through an influence (Orb of Dominance acts on these).
    pub influenced: bool,
    /// What Orb of Dominance turns this mod into: one tier up, or the elevated version
    /// of a T1 (`None`: its values are rerolled instead).
    pub upgrade: Option<u16>,
    stats: [StatRoll; MAX_STATS],
    n_stats: u8,
}

impl PoolMod {
    #[inline]
    pub fn groups(&self) -> &[u16] {
        &self.groups[..self.n_groups as usize]
    }
    #[inline]
    pub fn stats(&self) -> &[StatRoll] {
        &self.stats[..self.n_stats as usize]
    }
    #[inline]
    pub fn stat_slot(&self, stat: u32) -> Option<usize> {
        self.stats().iter().position(|s| s.stat == stat)
    }
    /// Only essences add this mod on this item (not a bench mod, not on the natural tier ladder).
    #[inline]
    pub fn essence_only(&self) -> bool {
        !self.ladder && !self.crafted
    }
    #[inline]
    pub fn blocked_by(&self, gs: &GroupSet) -> bool {
        self.groups().iter().any(|&g| gs.contains(g))
    }
}

#[derive(Clone, Debug)]
pub struct Pool {
    pub base: usize,
    pub ilvl: u32,
    pub influences: Vec<Influence>,
    pub dyn_tags: Vec<u32>,
    pub mods: Vec<PoolMod>,
    /// Dynamic-tag mask -> row of the weight tables (`u16::MAX`: unreachable).
    mask_row: Vec<u16>,
    /// Flattened `[row][mod]` weight table, one row per reachable tag mask.
    weights: Vec<u32>,
    /// Rollable mods grouped for fast picking, and `[row][run]` total weights.
    pub runs: Vec<ModRun>,
    run_weights: Vec<u64>,
    /// Pool-local group id -> `Db::groups` id.
    pub group_ids: Vec<u32>,
    by_def: HashMap<u32, u16>,
    pub rules: Rules,
    pub max_prefix: u8,
    pub max_suffix: u8,
    /// `mods[..n_rollable]` are the mods currency can roll (weight > 0 for some tags);
    /// bench, essence-only and elevated mods follow with zero weight.
    pub n_rollable: usize,
    /// Affix limits for magic items (1/1 unless the base's implicit changes them).
    pub magic_max_prefix: u8,
    pub magic_max_suffix: u8,
    pub is_jewel: bool,
    /// Rare mod count distribution for this item (from `rules`).
    rare_dist: Vec<(u8, u32)>,
    /// Cluster jewel enchant (passive skill id), if any.
    pub enchant: Option<String>,
    /// Names of the mod types present (for crafts that target a type by name).
    type_names: HashMap<u32, String>,
    type_ids: HashMap<String, u32>,
    /// Bench crafts available on this base: (pool mod, cost as (currency name, amount)).
    pub bench: Vec<(u16, Vec<(String, u32)>)>,
    /// Cost of removing crafted mods, if the bench can do it on this base.
    pub bench_remove: Option<Vec<(String, u32)>>,
    /// Pool mods of the bench crafts a strategy uses, by `Action::Bench` slot.
    pub bench_slots: Vec<u16>,
    /// Essences usable on this base: (index into `Db::essences`, pool mod forced).
    pub essences: Vec<(usize, u16)>,
    /// Essences a strategy uses, by `Action::Essence` slot: (pool mod forced, whether it
    /// can reroll a rare item, i.e. Shrieking tier or better).
    pub essence_slots: Vec<(u16, bool)>,
    /// Weight multiplier per pool mod for each fossil combination a strategy uses,
    /// by `Action::Fossil` slot.
    pub fossil_slots: Vec<Vec<f64>>,
}

/// Mod tags that harvest crafts select on (RePoE `implicit_tags` names), in the
/// order of `HarvestType`.
pub const HARVEST_TAGS: [&str; 16] = [
    "attack", "attribute", "caster", "chaos", "cold", "critical", "defences", "drop", "elemental", "fire", "life",
    "lightning", "mana", "minion", "physical", "speed",
];

impl Pool {
    pub fn build(
        db: &Db,
        base_name: &str,
        ilvl: u32,
        influences: &[Influence],
        enchant: Option<&str>,
        rules: Rules,
    ) -> Result<Pool> {
        let base_idx = db.find_base(base_name)?;
        let base = &db.bases[base_idx];
        let implicit = BaseImplicit::of(base);

        let mut tags: HashSet<u32> = base.tags.iter().copied().collect();
        for &inf in influences {
            match db.influence_tag(&base.item_class, inf) {
                Some(t) => {
                    tags.insert(t);
                }
                None => bail!("{} ({}) cannot have {} influence", base.name, base.item_class, inf.name()),
            }
        }

        // Cluster jewels: the enchant decides which notables can spawn.
        let mut enchant_id = None;
        if let Some(skills) = db.clusters.get(&base.name) {
            let Some(e) = enchant.filter(|e| !e.is_empty()) else {
                bail!("{} needs an enchant (the kind of passives it adds)", base.name);
            };
            let s = skills
                .iter()
                .find(|s| s.id == e || s.name.eq_ignore_ascii_case(e) || db.tags.name(s.tag) == e)
                .ok_or_else(|| anyhow::anyhow!("unknown {} enchant '{e}'", base.name))?;
            tags.insert(s.tag);
            enchant_id = Some(s.id.clone());
        } else if enchant.is_some_and(|e| !e.is_empty()) {
            bail!("{} cannot have a cluster jewel enchant", base.name);
        }

        let cands: Vec<u32> = (0..db.mods.len() as u32)
            .filter(|&i| {
                let m = &db.mods[i as usize];
                m.domain == base.domain && !m.essence_only
            })
            .collect();

        // Dynamic tags: added by some candidate AND referenced by some candidate's weights.
        let mut added = HashSet::new();
        let mut mentioned = HashSet::new();
        for &i in &cands {
            let m = &db.mods[i as usize];
            added.extend(m.adds_tags.iter().copied());
            mentioned.extend(m.spawn.iter().chain(&m.gen).map(|x| x.0));
        }
        let mut dyn_tags: Vec<u32> =
            added.intersection(&mentioned).filter(|t| !tags.contains(t)).copied().collect();
        dyn_tags.sort_unstable();
        if dyn_tags.len() > MAX_DYN_TAGS {
            bail!("too many dynamic tags ({}) for {}", dyn_tags.len(), base.name);
        }
        // Tag combinations an item can actually have: unions of what mods add (any mod,
        // bench and essence ones included). Usually far fewer than 2^tags, e.g. abyss
        // jewels' 13 weapon tags come in a few dozen combinations; the weight tables get
        // one row per reachable combination.
        let adds_mask = |m: &ModDef| {
            m.adds_tags
                .iter()
                .filter_map(|t| dyn_tags.iter().position(|d| d == t))
                .fold(0u16, |acc, b| acc | 1 << b)
        };
        let distinct: Vec<u16> = {
            let set: HashSet<u16> = db.mods.iter().map(adds_mask).filter(|&a| a != 0).collect();
            let mut v: Vec<u16> = set.into_iter().collect();
            v.sort_unstable();
            v
        };
        let mut row_masks: Vec<u16> = vec![0];
        let mut seen: HashSet<u16> = HashSet::from([0]);
        let mut k = 0;
        while k < row_masks.len() {
            let m = row_masks[k];
            k += 1;
            for &a in &distinct {
                if seen.insert(m | a) {
                    row_masks.push(m | a);
                }
            }
            if row_masks.len() > MAX_MASK_ROWS {
                bail!("too many dynamic tag combinations for {}", base.name);
            }
        }
        row_masks.sort_unstable();
        let mut mask_row = vec![u16::MAX; 1usize << dyn_tags.len()];
        for (r, &m) in row_masks.iter().enumerate() {
            mask_row[m as usize] = r as u16;
        }
        let n_rows = row_masks.len();

        let weight_of = |m: &ModDef, mask: usize| -> u32 {
            let has = |t: u32| {
                tags.contains(&t)
                    || dyn_tags.iter().enumerate().any(|(b, &d)| d == t && (mask >> b) & 1 == 1)
            };
            let sw = m.spawn.iter().find(|(t, _)| has(*t)).map_or(0, |x| x.1);
            if sw == 0 {
                return 0;
            }
            let gw = m.gen.iter().find(|(t, _)| has(*t)).map_or(100, |x| x.1);
            (sw as u64 * gw as u64 / 100) as u32
        };

        let mut kept: Vec<(u32, Vec<u32>)> = Vec::new();
        for &i in &cands {
            let m = &db.mods[i as usize];
            let ws: Vec<u32> = row_masks.iter().map(|&k| weight_of(m, k as usize)).collect();
            if ws.iter().any(|&w| w > 0) {
                kept.push((i, ws));
            }
        }

        // Tiers among all spawnable mods of the same type, before the ilvl filter.
        let mut by_type: HashMap<(u32, Affix), Vec<u32>> = HashMap::new();
        for (i, _) in &kept {
            let m = &db.mods[*i as usize];
            by_type.entry((m.mod_type, m.affix)).or_default().push(*i);
        }
        let mut tier_of: HashMap<u32, (u8, u8)> = HashMap::new();
        for v in by_type.values_mut() {
            v.sort_by(|&a, &b| {
                let (ma, mb) = (&db.mods[a as usize], &db.mods[b as usize]);
                mb.level.cmp(&ma.level).then_with(|| ma.id.cmp(&mb.id))
            });
            let n = v.len().min(255) as u8;
            for (rank, &i) in v.iter().enumerate() {
                tier_of.insert(i, ((rank + 1).min(255) as u8, n));
            }
        }

        kept.retain(|(i, _)| db.mods[*i as usize].level <= ilvl);
        // Bench crafts for this item class: zero-weight pool mods, tiered among themselves.
        let crafted_domain = db.domains.get("crafted");
        let mut bench_cost: HashMap<u32, Vec<(String, u32)>> = HashMap::new();
        for b in &db.bench {
            if b.item_classes.contains(&base.item_class) {
                bench_cost.entry(b.def).or_insert_with(|| b.cost.clone());
            }
        }
        let mut crafted: Vec<u32> = bench_cost.keys().copied().collect();
        crafted.sort_unstable();
        // Essences for this item class. Their mods may be essence-only or above the item
        // level; those join the pool with zero weight too (essences force them).
        let rollable_defs: HashSet<u32> = kept.iter().map(|k| k.0).collect();
        let natural_defs: HashSet<u32> = tier_of.keys().copied().collect();
        let essence_list: Vec<(usize, u32)> = db
            .essences
            .iter()
            .enumerate()
            .filter_map(|(k, e)| Some((k, *e.mods.get(&base.item_class)?)))
            .collect();
        let mut extra: Vec<u32> = crafted.clone();
        for &(_, d) in &essence_list {
            if !rollable_defs.contains(&d) && !extra.contains(&d) {
                extra.push(d);
            }
        }
        // Orb of Dominance: influenced mods spawn on one of this class's influence tags. Each
        // influenced top tier (T1) has an elevated version, Craft of Exile's `elevations`:
        // the type's "…Maven" mod. Those join the pool with zero weight and count as T1.
        let infl_tags: HashSet<u32> =
            db.influence_tags.get(&base.item_class).map(|v| v.iter().map(|x| x.1).collect()).unwrap_or_default();
        let is_influenced = |m: &ModDef| m.spawn.iter().any(|(t, w)| *w > 0 && infl_tags.contains(t));
        let mut elevated_of: HashMap<u32, u32> = HashMap::new(); // T1 def -> elevated def
        if !infl_tags.is_empty() {
            let maven: HashMap<(u32, Affix), u32> = (0..db.mods.len() as u32)
                .filter(|&i| {
                    let m = &db.mods[i as usize];
                    m.domain == base.domain && m.id.ends_with("Maven")
                })
                .map(|i| ((db.mods[i as usize].mod_type, db.mods[i as usize].affix), i))
                .collect();
            for (i, _) in &kept {
                let m = &db.mods[*i as usize];
                if tier_of[i].0 == 1 && is_influenced(m) {
                    if let Some(&e) = maven.get(&(m.mod_type, m.affix)) {
                        elevated_of.insert(*i, e);
                    }
                }
            }
        }
        let elevated_set: HashSet<u32> = elevated_of.values().copied().collect();
        for (&top, &e) in &elevated_of {
            if !extra.contains(&e) {
                extra.push(e);
            }
            let n = tier_of[&top].1;
            tier_of.insert(e, (1, n));
        }
        {
            // Tier the extra mods that aren't on a natural ladder among themselves.
            let mut by_type_c: HashMap<(u32, Affix, bool), Vec<u32>> = HashMap::new();
            for &i in extra.iter().filter(|i| !natural_defs.contains(i) && !elevated_set.contains(i)) {
                let m = &db.mods[i as usize];
                by_type_c.entry((m.mod_type, m.affix, Some(m.domain) == crafted_domain)).or_default().push(i);
            }
            for v in by_type_c.values_mut() {
                v.sort_by(|&a, &b| {
                    let (ma, mb) = (&db.mods[a as usize], &db.mods[b as usize]);
                    mb.level.cmp(&ma.level).then_with(|| mb.id.cmp(&ma.id))
                });
                let n = v.len().min(255) as u8;
                for (rank, &i) in v.iter().enumerate() {
                    let t = ((rank + 1).min(255) as u8, n);
                    tier_of.insert(i, t);
                }
            }
        }

        // Rank of each mod among its type's tiers that this item level can roll.
        let mut avail_of: HashMap<u32, (u8, u8)> = HashMap::new();
        {
            let mut by_type_avail: HashMap<(u32, Affix), Vec<u32>> = HashMap::new();
            for (i, _) in &kept {
                let m = &db.mods[*i as usize];
                by_type_avail.entry((m.mod_type, m.affix)).or_default().push(*i);
            }
            for v in by_type_avail.values_mut() {
                v.sort_by_key(|i| tier_of[i].0);
                let n = v.len().min(255) as u8;
                for (rank, &i) in v.iter().enumerate() {
                    avail_of.insert(i, ((rank + 1).min(255) as u8, n));
                }
            }
        }
        let harvest_tag_ids: Vec<Option<u32>> = HARVEST_TAGS.iter().map(|t| db.tags.get(t)).collect();
        kept.sort_by(|(a, _), (b, _)| {
            let (ma, mb) = (&db.mods[*a as usize], &db.mods[*b as usize]);
            (ma.affix, db.types.name(ma.mod_type), tier_of[a].0)
                .cmp(&(mb.affix, db.types.name(mb.mod_type), tier_of[b].0))
        });
        // Mods currency can roll come first; the zero-weight extras (bench, essence-only,
        // elevated) follow, so mod rolls only scan `mods[..n_rollable]`.
        let n_rollable = kept.len();
        for &i in &extra {
            kept.push((i, vec![0; n_rows]));
            avail_of.insert(i, tier_of[&i]);
        }
        if kept.len() > u16::MAX as usize {
            bail!("pool too large");
        }

        let mut group_local: HashMap<u32, u16> = HashMap::new();
        let mut group_ids = Vec::new();
        let mut mods = Vec::with_capacity(kept.len());
        for (i, _) in &kept {
            let m = &db.mods[*i as usize];
            if m.groups.len() > MAX_MOD_GROUPS {
                bail!("mod {} has {} groups (max {MAX_MOD_GROUPS})", m.id, m.groups.len());
            }
            if m.stats.len() > MAX_STATS {
                bail!("mod {} has {} stats (max {MAX_STATS})", m.id, m.stats.len());
            }
            let mut groups = [0u16; MAX_MOD_GROUPS];
            for (k, g) in m.groups.iter().enumerate() {
                let next = group_local.len() as u16;
                groups[k] = *group_local.entry(*g).or_insert_with(|| {
                    group_ids.push(*g);
                    next
                });
            }
            let mut stats = [StatRoll::default(); MAX_STATS];
            for (k, s) in m.stats.iter().enumerate() {
                stats[k] = StatRoll { stat: s.stat, min: implicit.scale(s.min, m.affix), max: implicit.scale(s.max, m.affix) };
            }
            let adds = adds_mask(m);
            let (tier, tier_count) = tier_of[i];
            mods.push(PoolMod {
                def: *i,
                mod_type: m.mod_type,
                affix: m.affix,
                level: m.level,
                groups,
                n_groups: m.groups.len() as u8,
                tier,
                tier_count,
                adds,
                htags: harvest_tag_ids
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| t.is_some_and(|t| m.implicit_tags.contains(&t)))
                    .fold(0u16, |acc, (b, _)| acc | 1 << b),
                avail_rank: avail_of[i].0,
                avail_count: avail_of[i].1,
                crafted: Some(m.domain) == crafted_domain,
                rollable: rollable_defs.contains(i),
                ladder: natural_defs.contains(i) || elevated_set.contains(i),
                influenced: is_influenced(m) || elevated_set.contains(i),
                upgrade: None,
                meta: meta::of(db, m),
                stats,
                n_stats: m.stats.len() as u8,
            });
        }
        if group_ids.len() > MAX_GROUPS {
            bail!("too many mod groups ({}) for {}", group_ids.len(), base.name);
        }

        let n = kept.len();
        let mut weights = vec![0u32; n_rows * n];
        for (j, (_, ws)) in kept.iter().enumerate() {
            for (row, &w) in ws.iter().enumerate() {
                weights[row * n + j] = w;
            }
        }
        // Runs of consecutive rollable mods sharing everything eligibility depends on
        // (affix, mod groups, harvest tags), with each run's total weight per tag mask:
        // mod rolls check each run once instead of each mod (see `currency::add_random_mod`).
        let mut runs: Vec<ModRun> = Vec::new();
        for j in 0..n_rollable {
            let same = runs.last().is_some_and(|r| {
                let a = &mods[r.start as usize];
                let b = &mods[j];
                a.affix == b.affix && a.groups() == b.groups() && a.htags == b.htags
            });
            if same {
                runs.last_mut().unwrap().end = j as u16 + 1;
            } else {
                runs.push(ModRun { start: j as u16, end: j as u16 + 1 });
            }
        }
        let mut run_weights = vec![0u64; n_rows * runs.len()];
        for row in 0..n_rows {
            for (k, r) in runs.iter().enumerate() {
                run_weights[row * runs.len() + k] =
                    (r.start..r.end).map(|j| weights[row * n + j as usize] as u64).sum();
            }
        }
        let by_def: HashMap<u32, u16> = mods.iter().enumerate().map(|(j, pm)| (pm.def, j as u16)).collect();
        // Orb of Dominance upgrade targets: elevated version of a T1, else the next tier up
        // that can roll here (Craft of Exile: next mod of the group in the item's mod pool).
        for j in 0..mods.len() {
            if !mods[j].influenced {
                continue;
            }
            let def = mods[j].def;
            let up = if let Some(e) = elevated_of.get(&def) {
                by_def.get(e).copied()
            } else if mods[j].rollable && !elevated_set.contains(&def) {
                let (ty, affix, tier) = (mods[j].mod_type, mods[j].affix, mods[j].tier);
                mods.iter()
                    .position(|m| m.rollable && m.mod_type == ty && m.affix == affix && m.tier + 1 == tier)
                    .map(|k| k as u16)
            } else {
                None
            };
            mods[j].upgrade = up;
        }
        let essences: Vec<(usize, u16)> = essence_list.iter().map(|&(k, d)| (k, by_def[&d])).collect();
        let bench = crafted.iter().map(|d| (by_def[d], bench_cost[d].clone())).collect();

        let domain = db.domains.name(base.domain);
        let type_names_map: HashMap<u32, String> =
            mods.iter().map(|pm| (pm.mod_type, db.types.name(pm.mod_type).to_string())).collect();
        // Cluster jewels ("affliction" domain) follow jewel affix limits.
        let is_jewel = domain == "jewel" || domain == "abyss_jewel" || domain == "affliction_jewel";
        // Affix limits: 3/3 (jewels 2/2), changed by the base's implicit (e.g. Simplex Amulet: -2
        // prefixes, -1 suffix). Magic items get 1/1 changed the same way, kept within 0..=2; this
        // reproduces Craft of Exile's per-base tables (`customMaximumAffixesPerTypes*`).
        let cap = if is_jewel { 2 } else { 3 };
        let side = |delta: i32, user: Option<u8>| user.unwrap_or((cap + delta).clamp(0, 6) as u8);
        let (max_p, max_s) = (side(implicit.prefixes, rules.max_prefixes), side(implicit.suffixes, rules.max_suffixes));
        let rare_dist = rules.rare_mod_count_for(max_p, max_s, is_jewel);
        rules.validate(max_p, max_s, &rare_dist)?;
        Ok(Pool {
            base: base_idx,
            ilvl,
            influences: influences.to_vec(),
            dyn_tags,
            mask_row,
            mods,
            weights,
            runs,
            run_weights,
            group_ids,
            by_def,
            max_prefix: max_p,
            n_rollable,
            magic_max_prefix: (1 + implicit.prefixes).clamp(0, 2) as u8,
            max_suffix: max_s,
            magic_max_suffix: (1 + implicit.suffixes).clamp(0, 2) as u8,
            is_jewel,
            rare_dist,
            enchant: enchant_id,
            type_ids: type_names_map.iter().map(|(&id, name)| (name.clone(), id)).collect(),
            type_names: type_names_map,
            bench,
            bench_slots: Vec::new(),
            essences,
            essence_slots: Vec::new(),
            fossil_slots: Vec::new(),
            bench_remove: db
                .bench_remove
                .as_ref()
                .filter(|b| b.item_classes.contains(&base.item_class))
                .map(|b| b.cost.clone()),
            rules,
        })
    }

    /// Spawn weights for every pool mod given the item's dynamic-tag mask.
    #[inline]
    pub fn weights(&self, mask: u16) -> &[u32] {
        let n = self.mods.len();
        let s = self.mask_row[mask as usize] as usize * n;
        &self.weights[s..s + n]
    }

    /// Total weight of each run in `runs` given the item's dynamic-tag mask.
    #[inline]
    pub fn run_weights(&self, mask: u16) -> &[u64] {
        let n = self.runs.len();
        let s = self.mask_row[mask as usize] as usize * n;
        &self.run_weights[s..s + n]
    }

    /// RePoE type name of a pool mod (e.g. "FireResistance").
    /// The `Db::types` id of a RePoE type name present in this pool (e.g. "FireResistance").
    pub fn type_id(&self, name: &str) -> Option<u32> {
        self.type_ids.get(name).copied()
    }

    pub fn mod_type_name(&self, pm: u16) -> &str {
        self.type_names.get(&self.mods[pm as usize].mod_type).map_or("", |s| s.as_str())
    }

    pub fn lookup(&self, db: &Db, id: &str) -> Option<u16> {
        self.by_def.get(db.mod_index.get(id)?).copied()
    }

    pub fn def<'a>(&self, db: &'a Db, pm: u16) -> &'a ModDef {
        &db.mods[self.mods[pm as usize].def as usize]
    }

    /// Mod count odds for rare results (Craft of Exile's table for this item's affix caps).
    pub fn rare_mod_count(&self) -> &[(u8, u32)] {
        &self.rare_dist
    }
}

/// Meta-craft effects ("Prefixes Cannot Be Changed", multimod, ...) as bits.
pub mod meta {
    use craft_data::{Db, ModDef};

    pub const LOCK_PREFIXES: u16 = 1;
    pub const LOCK_SUFFIXES: u16 = 2;
    /// "1 / 2 Prefix(es) Cannot Be Changed": that many random prefixes are kept.
    pub const KEEP_ONE_PREFIX: u16 = 4;
    pub const KEEP_TWO_PREFIXES: u16 = 8;
    pub const KEEP_ONE_SUFFIX: u16 = 16;
    pub const KEEP_TWO_SUFFIXES: u16 = 32;
    pub const NO_ATTACK: u16 = 64;
    pub const NO_CASTER: u16 = 128;
    pub const MULTIMOD: u16 = 256;

    pub fn of(db: &Db, m: &ModDef) -> u16 {
        let mut bits = 0;
        for s in &m.stats {
            bits |= match db.stats.name(s.stat) {
                "item_generation_cannot_change_prefixes" => LOCK_PREFIXES,
                "item_generation_cannot_change_suffixes" => LOCK_SUFFIXES,
                "item_generation_cannot_change_x_prefixes" if s.max >= 2 => KEEP_TWO_PREFIXES,
                "item_generation_cannot_change_x_prefixes" => KEEP_ONE_PREFIX,
                "item_generation_cannot_change_x_suffixes" if s.max >= 2 => KEEP_TWO_SUFFIXES,
                "item_generation_cannot_change_x_suffixes" => KEEP_ONE_SUFFIX,
                "item_generation_cannot_roll_attack_affixes" => NO_ATTACK,
                "item_generation_cannot_roll_caster_affixes" => NO_CASTER,
                "item_generation_can_have_multiple_crafted_mods" => MULTIMOD,
                _ => 0,
            };
        }
        bits
    }

    /// How many random mods of a side a "1/2 cannot be changed" meta-craft keeps.
    pub fn keep_count(flags: u16, prefix: bool) -> usize {
        let (one, two) = if prefix { (KEEP_ONE_PREFIX, KEEP_TWO_PREFIXES) } else { (KEEP_ONE_SUFFIX, KEEP_TWO_SUFFIXES) };
        if flags & two != 0 {
            2
        } else if flags & one != 0 {
            1
        } else {
            0
        }
    }
}

/// What a base's implicit mods change about crafting (e.g. Simplex Amulet: "-2 Prefix
/// Modifiers allowed, -1 Suffix Modifier allowed, 100% increased Explicit Modifier
/// magnitudes").
#[derive(Clone, Copy, Debug, Default)]
pub struct BaseImplicit {
    pub prefixes: i32,
    pub suffixes: i32,
    /// Percent increase of explicit mod values.
    pub magnitude: i32,
    /// Extra percent increase for prefixes / suffixes only (Heist bases, e.g. Cogwork Ring:
    /// "25% increased Suffix Modifier magnitudes").
    pub prefix_magnitude: i32,
    pub suffix_magnitude: i32,
}

impl BaseImplicit {
    pub fn of(base: &craft_data::BaseDef) -> BaseImplicit {
        let mut b = BaseImplicit::default();
        for (stat, v) in &base.implicit_stats {
            match stat.as_str() {
                "local_maximum_prefixes_allowed_+" => b.prefixes += v,
                "local_maximum_suffixes_allowed_+" => b.suffixes += v,
                "local_explicit_mod_effect_+%" => b.magnitude += v,
                "local_prefix_mod_effect_+%" => b.prefix_magnitude += v,
                "local_suffix_mod_effect_+%" => b.suffix_magnitude += v,
                _ => {}
            }
        }
        b
    }

    /// An explicit mod value after the magnitude increases for its side (rounded toward zero).
    pub fn scale(self, v: i32, affix: Affix) -> i32 {
        let side = match affix {
            Affix::Prefix => self.prefix_magnitude,
            Affix::Suffix => self.suffix_magnitude,
        };
        let pct = self.magnitude + side;
        if pct == 0 {
            v
        } else {
            (v as i64 * (100 + pct) as i64 / 100) as i32
        }
    }
}

/// Consecutive rollable mods (`mods[start..end]`) that are equally eligible for any item:
/// same affix, mod groups and harvest tags.
#[derive(Clone, Copy, Debug)]
pub struct ModRun {
    pub start: u16,
    pub end: u16,
}
