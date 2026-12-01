//! A crafted item: rarity plus up to `MAX_MODS` rolled explicit mods.
//! `Copy` and allocation-free so simulations stay fast.

use crate::pool::{meta, GroupSet, Pool, MAX_STATS};
use crate::rng::Rng;
use craft_data::Affix;
use serde::{Deserialize, Serialize};

pub const MAX_MODS: usize = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Rarity {
    #[default]
    Normal,
    Magic,
    Rare,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RolledMod {
    /// Index into `Pool::mods`.
    pub pm: u16,
    pub fractured: bool,
    pub values: [i32; MAX_STATS],
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Item {
    pub rarity: Rarity,
    len: u8,
    mods: [RolledMod; MAX_MODS],
    pub groups: GroupSet,
    pub n_prefix: u8,
    pub n_suffix: u8,
    /// Dynamic tags present (bitmask over `Pool::dyn_tags`).
    pub mask: u16,
    /// Meta-craft effects present (`pool::meta` bits).
    pub flags: u16,
    /// Number of crafted (bench) mods.
    pub n_crafted: u8,
}

impl Item {
    pub fn new(rarity: Rarity) -> Item {
        Item { rarity, ..Default::default() }
    }

    #[inline]
    pub fn mods(&self) -> &[RolledMod] {
        &self.mods[..self.len as usize]
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len as usize
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn push(&mut self, pool: &Pool, rm: RolledMod) {
        assert!((self.len as usize) < MAX_MODS, "item mod capacity exceeded");
        let pm = &pool.mods[rm.pm as usize];
        for &g in pm.groups() {
            self.groups.insert(g);
        }
        match pm.affix {
            Affix::Prefix => self.n_prefix += 1,
            Affix::Suffix => self.n_suffix += 1,
        }
        self.mask |= pm.adds;
        self.flags |= pm.meta;
        self.n_crafted += pm.crafted as u8;
        self.mods[self.len as usize] = rm;
        self.len += 1;
    }

    fn rebuild(&mut self, pool: &Pool) {
        let mods = self.mods;
        let len = self.len as usize;
        self.len = 0;
        self.groups = GroupSet::default();
        self.n_prefix = 0;
        self.n_suffix = 0;
        self.mask = 0;
        self.flags = 0;
        self.n_crafted = 0;
        for m in &mods[..len] {
            self.push(pool, *m);
        }
    }

    pub fn remove_at(&mut self, i: usize, pool: &Pool) {
        let len = self.len as usize;
        self.mods.copy_within(i + 1..len, i);
        self.len -= 1;
        self.rebuild(pool);
    }

    pub fn clear_unfractured(&mut self, pool: &Pool) {
        let mut k = 0;
        for i in 0..self.len as usize {
            if self.mods[i].fractured {
                self.mods[k] = self.mods[i];
                k += 1;
            }
        }
        if k != self.len as usize {
            self.len = k as u8;
            self.rebuild(pool);
        }
    }

    /// Mods (bitmask over mod index) a meta-craft protects from a reroll or annulment,
    /// like Craft of Exile's `removeAllAffixes` / `getRemovableModifiers`: every mod on a
    /// side whose "cannot be changed" craft is present, and with `partial` also 1 or 2
    /// random mods of a side under "N prefixes/suffixes cannot be changed" (picked among
    /// all that side's mods, fractured ones included).
    pub fn protected(&self, pool: &Pool, rng: &mut Rng, partial: bool) -> u16 {
        // Hot path (every reroll): no "cannot be changed" craft, nothing protected.
        const LOCKS: u16 = meta::LOCK_PREFIXES
            | meta::LOCK_SUFFIXES
            | meta::KEEP_ONE_PREFIX
            | meta::KEEP_TWO_PREFIXES
            | meta::KEEP_ONE_SUFFIX
            | meta::KEEP_TWO_SUFFIXES;
        if self.flags & LOCKS == 0 {
            return 0;
        }
        let mut bits = 0u16;
        for (prefix, lock) in [(true, meta::LOCK_PREFIXES), (false, meta::LOCK_SUFFIXES)] {
            let side: Vec<usize> = (0..self.len as usize)
                .filter(|&i| (pool.mods[self.mods[i].pm as usize].affix == Affix::Prefix) == prefix)
                .collect();
            if self.flags & lock != 0 {
                for i in side {
                    bits |= 1 << i;
                }
                continue;
            }
            let k = if partial { meta::keep_count(self.flags, prefix) } else { 0 };
            let mut cands = side;
            for _ in 0..k.min(cands.len()) {
                let j = rng.below(cands.len() as u64) as usize;
                bits |= 1 << cands.swap_remove(j);
            }
        }
        bits
    }

    /// Remove what a reroll removes: everything except fractured and `protected` mods.
    pub fn clear_changeable(&mut self, pool: &Pool, rng: &mut Rng, partial: bool) {
        let keep = self.protected(pool, rng, partial);
        let mut k = 0;
        for i in 0..self.len as usize {
            if self.mods[i].fractured || keep >> i & 1 == 1 {
                self.mods[k] = self.mods[i];
                k += 1;
            }
        }
        if k != self.len as usize {
            self.len = k as u8;
            self.rebuild(pool);
        }
    }

    /// Keep only the mods for which `keep` returns true.
    pub fn retain(&mut self, pool: &Pool, keep: impl Fn(&RolledMod) -> bool) {
        let mut k = 0;
        for i in 0..self.len as usize {
            if keep(&self.mods[i]) {
                self.mods[k] = self.mods[i];
                k += 1;
            }
        }
        if k != self.len as usize {
            self.len = k as u8;
            self.rebuild(pool);
        }
    }

    pub fn mods_mut(&mut self) -> &mut [RolledMod] {
        &mut self.mods[..self.len as usize]
    }

    #[inline]
    pub fn max_prefix(&self, pool: &Pool) -> u8 {
        match self.rarity {
            Rarity::Normal => 0,
            Rarity::Magic => pool.magic_max_prefix,
            Rarity::Rare => pool.max_prefix,
        }
    }

    #[inline]
    pub fn max_suffix(&self, pool: &Pool) -> u8 {
        match self.rarity {
            Rarity::Normal => 0,
            Rarity::Magic => pool.magic_max_suffix,
            Rarity::Rare => pool.max_suffix,
        }
    }

    #[inline]
    pub fn open_prefixes(&self, pool: &Pool) -> u8 {
        self.max_prefix(pool).saturating_sub(self.n_prefix)
    }

    #[inline]
    pub fn open_suffixes(&self, pool: &Pool) -> u8 {
        self.max_suffix(pool).saturating_sub(self.n_suffix)
    }
}

/// Roll uniform values for a pool mod.
#[inline]
pub fn roll_mod(pool: &Pool, pm: u16, rng: &mut Rng) -> RolledMod {
    let mut values = [0i32; MAX_STATS];
    for (k, s) in pool.mods[pm as usize].stats().iter().enumerate() {
        values[k] = rng.range_i32(s.min, s.max);
    }
    RolledMod { pm, fractured: false, values }
}

/// Re-roll the values of an existing mod.
#[inline]
pub fn reroll_values(pool: &Pool, m: &mut RolledMod, rng: &mut Rng) {
    for (k, s) in pool.mods[m.pm as usize].stats().iter().enumerate() {
        m.values[k] = rng.range_i32(s.min, s.max);
    }
}
