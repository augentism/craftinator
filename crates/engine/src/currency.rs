//! Basic PoE1 currency orbs.

use crate::item::{reroll_values, roll_mod, Item, Rarity};
use crate::pool::{ModRun, Pool};
use crate::rng::Rng;
use craft_data::Affix;
use serde::Deserialize;
use std::fmt;
use std::str::FromStr;

/// Declares `Currency`, its JSON names, `Currency::ALL` and `N_CURRENCY` from one
/// list, so a new orb can't be left out of any of them.
macro_rules! currencies {
    ($($variant:ident => $name:literal),* $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum Currency {
            $($variant),*
        }

        /// Number of currencies: size of the orb part of usage/price arrays.
        pub const N_CURRENCY: usize = [$($name),*].len();

        impl Currency {
            /// Every currency, in declaration (= index) order.
            pub const ALL: [Currency; N_CURRENCY] = [$(Currency::$variant),*];

            /// Stable JSON name.
            pub fn name(self) -> &'static str {
                match self {
                    $(Currency::$variant => $name),*
                }
            }
        }
    };
}

currencies! {
    Transmutation => "transmutation",
    Augmentation => "augmentation",
    Alteration => "alteration",
    Regal => "regal",
    Alchemy => "alchemy",
    Chaos => "chaos",
    Exalted => "exalted",
    Scouring => "scouring",
    Annulment => "annulment",
    Divine => "divine",
    Dominance => "dominance",
}

impl Currency {
    #[inline]
    pub fn index(self) -> usize {
        self as usize
    }
}

impl fmt::Display for Currency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Currency {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "transmutation" | "transmute" | "trans" => Currency::Transmutation,
            "augmentation" | "augment" | "aug" => Currency::Augmentation,
            "alteration" | "alt" => Currency::Alteration,
            "regal" => Currency::Regal,
            "alchemy" | "alch" => Currency::Alchemy,
            "chaos" => Currency::Chaos,
            "exalted" | "exalt" | "ex" => Currency::Exalted,
            "scouring" | "scour" => Currency::Scouring,
            "annulment" | "annul" => Currency::Annulment,
            "divine" | "div" => Currency::Divine,
            "dominance" | "orb of dominance" => Currency::Dominance,
            _ => return Err(format!("unknown currency '{s}'")),
        })
    }
}

impl<'de> Deserialize<'de> for Currency {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

pub type ApplyResult = Result<(), &'static str>;

/// Which mod count table a fill uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModCount {
    /// `rules.magic_mod_count`
    Magic,
    /// The item's rare table (`Pool::rare_mod_count`).
    Rare,
}

/// One step of what an orb does. Simulation (`apply`), EV and `calc` all interpret
/// these, so a new orb is usually just a new `OrbSpec`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Remove what a reroll removes: all but fractured and meta-craft protected mods.
    Clear,
    /// Set the rarity.
    SetRarity(Rarity),
    /// Roll a mod count and add random mods until the item has that many.
    Fill(ModCount),
    /// Add one random mod; with `required`, fail when none can be added.
    AddOne { required: bool },
    /// Remove one random removable mod.
    RemoveOne,
    /// Reroll the values of every changeable mod.
    RerollValues,
    /// Orb of Dominance (Craft of Exile `dominance`): remove a random influenced mod that
    /// isn't on a locked side, then upgrade a random remaining influenced mod: its
    /// elevated version if it's T1, else one tier up, else reroll its values. Needs at
    /// least 2 influenced mods.
    Dominate,
    /// With no mods left, the item becomes normal (scouring).
    NormalIfEmpty,
}

/// What an orb needs and does.
#[derive(Clone, Copy, Debug)]
pub struct OrbSpec {
    /// Rarities it can be used on.
    pub needs: &'static [Rarity],
    /// Needs an open prefix or suffix.
    pub needs_room: bool,
    pub steps: &'static [Step],
}

impl Currency {
    pub fn spec(self) -> OrbSpec {
        use Rarity::{Magic, Normal, Rare};
        use Step::*;
        let (needs, needs_room, steps): (&'static [Rarity], bool, &'static [Step]) = match self {
            Currency::Transmutation => (&[Normal], false, &[SetRarity(Magic), Fill(ModCount::Magic)]),
            Currency::Augmentation => (&[Magic], true, &[AddOne { required: true }]),
            Currency::Alteration => (&[Magic], false, &[Clear, Fill(ModCount::Magic)]),
            Currency::Regal => (&[Magic], false, &[SetRarity(Rare), AddOne { required: false }]),
            Currency::Alchemy => (&[Normal], false, &[SetRarity(Rare), Fill(ModCount::Rare)]),
            Currency::Chaos => (&[Rare], false, &[Clear, Fill(ModCount::Rare)]),
            Currency::Exalted => (&[Rare], true, &[AddOne { required: true }]),
            Currency::Scouring => (&[Magic, Rare], false, &[Clear, NormalIfEmpty]),
            Currency::Annulment => (&[Magic, Rare], false, &[RemoveOne]),
            Currency::Divine => (&[Magic, Rare], false, &[RerollValues]),
            Currency::Dominance => (&[Magic, Rare], false, &[Dominate]),
        };
        OrbSpec { needs, needs_room, steps }
    }

    /// Whether the orb starts by clearing the item (so the incoming mods don't matter).
    pub fn rerolls(self) -> bool {
        self.spec().steps.first() == Some(&Step::Clear)
    }
}

fn rarity_error(needs: &[Rarity]) -> &'static str {
    match needs {
        [Rarity::Normal] => "item must be normal",
        [Rarity::Magic] => "item must be magic",
        [Rarity::Rare] => "item must be rare",
        [Rarity::Magic, Rarity::Rare] => "item must be magic or rare",
        [Rarity::Normal, Rarity::Rare] => "item must be normal or rare",
        _ => "wrong item rarity",
    }
}

fn has_room(pool: &Pool, item: &Item) -> ApplyResult {
    if item.open_prefixes(pool) > 0 || item.open_suffixes(pool) > 0 {
        Ok(())
    } else {
        Err("no open affix")
    }
}

/// Check whether `c` can be applied to `item`, without changing it.
pub fn check(c: Currency, pool: &Pool, item: &Item) -> ApplyResult {
    let spec = c.spec();
    if !spec.needs.contains(&item.rarity) {
        return Err(rarity_error(spec.needs));
    }
    if spec.needs_room {
        has_room(pool, item)?;
    }
    // Only certain failures are caught here. Under "1/2 prefixes (suffixes) cannot be
    // changed" the protected mods are picked at random when the orb is used, so `apply`
    // can still find nothing to remove; Craft of Exile's annul errors then too.
    if spec.steps.contains(&Step::RemoveOne) && removable_sure(pool, item) == 0 {
        return Err("no removable mod");
    }
    if spec.steps.contains(&Step::Dominate) {
        let infl = influenced_mods(pool, item);
        if infl.len() < 2 {
            return Err("needs at least 2 influenced mods");
        }
        let locked = item.protected(pool, &mut Rng::seed(0), false);
        if infl.iter().all(|&i| locked >> i & 1 == 1) {
            return Err("no influenced mod can be removed");
        }
    }
    Ok(())
}

/// Apply a currency. On error the item is unchanged.
pub fn apply(c: Currency, pool: &Pool, item: &mut Item, rng: &mut Rng) -> ApplyResult {
    check(c, pool, item)?;
    let mut it = *item;
    for &step in c.spec().steps {
        apply_step(step, pool, &mut it, rng)?;
    }
    *item = it;
    Ok(())
}

/// Simulate one orb step.
pub fn apply_step(step: Step, pool: &Pool, item: &mut Item, rng: &mut Rng) -> ApplyResult {
    match step {
        Step::Clear => item.clear_changeable(pool, rng, true),
        Step::SetRarity(r) => item.rarity = r,
        Step::Fill(t) => fill_to(pool, item, rng, mod_count(pool, t)),
        Step::AddOne { required } => {
            if !add_random_mod(pool, item, rng) && required {
                return Err("no eligible mod to add");
            }
        }
        Step::RemoveOne => {
            if !annul(pool, item, rng) {
                return Err("every mod is protected");
            }
        }
        Step::RerollValues => {
            let locked = item.protected(pool, rng, false);
            for (i, m) in item.mods_mut().iter_mut().enumerate() {
                if !m.fractured && locked >> i & 1 == 0 {
                    reroll_values(pool, m, rng);
                }
            }
        }
        Step::NormalIfEmpty => {
            if item.is_empty() {
                item.rarity = Rarity::Normal;
            }
        }
        Step::Dominate => dominate(pool, item, rng)?,
    }
    Ok(())
}

/// Indexes (into `item.mods()`) of the influenced mods.
fn influenced_mods(pool: &Pool, item: &Item) -> Vec<usize> {
    (0..item.len()).filter(|&i| pool.mods[item.mods()[i].pm as usize].influenced).collect()
}

/// Orb of Dominance, as in Craft of Exile's `dominance`.
fn dominate(pool: &Pool, item: &mut Item, rng: &mut Rng) -> ApplyResult {
    let infl = influenced_mods(pool, item);
    if infl.len() < 2 {
        return Err("needs at least 2 influenced mods");
    }
    // Remove one, skipping mods on a side locked by "cannot be changed".
    let locked = item.protected(pool, rng, false);
    let removable: Vec<usize> = infl.iter().copied().filter(|&i| locked >> i & 1 == 0).collect();
    if removable.is_empty() {
        return Err("no influenced mod can be removed");
    }
    item.remove_at(removable[rng.below(removable.len() as u64) as usize], pool);
    // Upgrade one of the influenced mods left.
    let left = influenced_mods(pool, item);
    let k = left[rng.below(left.len() as u64) as usize];
    let m = item.mods()[k];
    match pool.mods[m.pm as usize].upgrade {
        Some(up) => {
            item.remove_at(k, pool);
            // A fresh mod, as in Craft of Exile (removeModifier + addModifier): an upgraded
            // fractured mod is no longer fractured.
            item.push(pool, roll_mod(pool, up, rng));
        }
        None => reroll_values(pool, &mut item.mods_mut()[k], rng),
    }
    Ok(())
}

/// The mod count table a fill step uses.
pub fn mod_count(pool: &Pool, t: ModCount) -> &[(u8, u32)] {
    match t {
        ModCount::Magic => &pool.rules.magic_mod_count,
        ModCount::Rare => pool.rare_mod_count(),
    }
}

/// Roll a target mod count and add mods until the item has that many.
fn fill_to(pool: &Pool, item: &mut Item, rng: &mut Rng, dist: &[(u8, u32)]) {
    let n = rng.weighted(dist) as usize;
    while item.len() < n {
        if !add_random_mod(pool, item, rng) {
            break;
        }
    }
}

/// Whether the mods of `run` can be added to `item`: side open, no mod group taken, not
/// blocked by a meta-craft. The same for every mod of a run (see `pool::ModRun`).
#[inline]
fn run_ok(pool: &Pool, item: &Item, run: &ModRun, open_p: bool, open_s: bool) -> bool {
    let pm = &pool.mods[run.start as usize];
    let open = match pm.affix {
        Affix::Prefix => open_p,
        Affix::Suffix => open_s,
    };
    open && !pm.blocked_by(&item.groups) && !meta_blocks(pool, item, run.start as usize)
}

/// Add one random mod respecting affix caps, mod groups and current tag
/// weights. Returns false when nothing can be added.
///
/// The hot path of every simulation: eligibility is checked once per run of equal mods,
/// using precomputed run weights. Mods are still picked in pool order, so for a given RNG
/// state the result is the same as checking every mod.
pub fn add_random_mod(pool: &Pool, item: &mut Item, rng: &mut Rng) -> bool {
    let open_p = item.open_prefixes(pool) > 0;
    let open_s = item.open_suffixes(pool) > 0;
    if !open_p && !open_s {
        return false;
    }
    let rw = pool.run_weights(item.mask);
    let total: u64 = pool
        .runs
        .iter()
        .zip(rw)
        .filter(|(run, _)| run_ok(pool, item, run, open_p, open_s))
        .map(|(_, &w)| w)
        .sum();
    if total == 0 {
        return false;
    }
    let weights = pool.weights(item.mask);
    let mut r = rng.below(total);
    let mut pick = 0;
    for (run, &w) in pool.runs.iter().zip(rw) {
        if w == 0 || !run_ok(pool, item, run, open_p, open_s) {
            continue;
        }
        if r >= w {
            r -= w;
            continue;
        }
        let (a, b) = (run.start as usize, run.end as usize);
        for (i, &wi) in (a..b).zip(&weights[a..b]) {
            let wi = wi as u64;
            if r < wi {
                pick = i;
                break;
            }
            r -= wi;
        }
        break;
    }
    let rm = roll_mod(pool, pick as u16, rng);
    item.push(pool, rm);
    true
}

/// Like `add_random_mod`, but each eligible mod's weight is multiplied by
/// `mult(pool mod index)`; a multiplier of 0 excludes the mod. Used by harvest
/// crafts (forced types, "more common", "more/less likely", high tiers) and fossils.
pub fn add_random_mod_weighted(pool: &Pool, item: &mut Item, rng: &mut Rng, mult: impl Fn(usize) -> f64) -> bool {
    let open_p = item.open_prefixes(pool) > 0;
    let open_s = item.open_suffixes(pool) > 0;
    if !open_p && !open_s {
        return false;
    }
    let weights = pool.weights(item.mask);
    let rw = pool.run_weights(item.mask);
    // Per-mod weights (they differ by `mult`), but ineligible runs are skipped whole.
    let each = |f: &mut dyn FnMut(usize, f64) -> bool| {
        for (run, &w) in pool.runs.iter().zip(rw) {
            if w == 0 || !run_ok(pool, item, run, open_p, open_s) {
                continue;
            }
            let (a, b) = (run.start as usize, run.end as usize);
            for (i, &wi) in (a..b).zip(&weights[a..b]) {
                if wi == 0 {
                    continue;
                }
                let x = wi as f64 * mult(i);
                if x > 0.0 && f(i, x) {
                    return;
                }
            }
        }
    };
    let mut total = 0.0;
    each(&mut |_, x| {
        total += x;
        false
    });
    if total <= 0.0 {
        return false;
    }
    let mut r = rng.unit() * total;
    let mut pick = None;
    each(&mut |i, x| {
        pick = Some(i);
        if r < x {
            return true;
        }
        r -= x;
        false
    });
    let Some(pick) = pick else { return false };
    let rm = roll_mod(pool, pick as u16, rng);
    item.push(pool, rm);
    true
}

/// Mods annulment can certainly pick: not fractured and not on a locked side.
fn removable_sure(pool: &Pool, item: &Item) -> usize {
    let mut rng = Rng::seed(0); // unused: no partial protection
    let locked = item.protected(pool, &mut rng, false);
    (0..item.len()).filter(|&i| !item.mods()[i].fractured && locked >> i & 1 == 0).count()
}

/// Remove one random mod that isn't fractured or protected by a meta-craft
/// (Craft of Exile `getRemovableModifiers`). Returns false if none could be removed.
pub fn annul(pool: &Pool, item: &mut Item, rng: &mut Rng) -> bool {
    annul_among(pool, item, rng, item.len())
}

/// `annul`, choosing only among the first `upto` mods.
pub fn annul_among(pool: &Pool, item: &mut Item, rng: &mut Rng, upto: usize) -> bool {
    let protected = item.protected(pool, rng, true);
    let removable: Vec<usize> =
        (0..upto).filter(|&i| !item.mods()[i].fractured && protected >> i & 1 == 0).collect();
    if removable.is_empty() {
        return false;
    }
    let k = removable[rng.below(removable.len() as u64) as usize];
    item.remove_at(k, pool);
    true
}

/// Whether a meta-craft on the item ("Cannot roll Attack/Caster Modifiers") blocks pool mod `i`.
#[inline]
pub fn meta_blocks(pool: &Pool, item: &Item, i: usize) -> bool {
    use crate::action::HarvestType;
    use crate::pool::meta;
    let h = pool.mods[i].htags;
    (item.flags & meta::NO_ATTACK != 0 && h & HarvestType::Attack.bit() != 0)
        || (item.flags & meta::NO_CASTER != 0 && h & HarvestType::Caster.bit() != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_currency_is_listed_and_specified() {
        for (i, c) in Currency::ALL.iter().enumerate() {
            assert_eq!(c.index(), i, "{c} is out of order in Currency::ALL");
            assert_eq!(c.name().parse::<Currency>().unwrap(), *c, "{c} name doesn't round-trip");
            let s = c.spec();
            assert!(!s.needs.is_empty() && !s.steps.is_empty(), "{c} has an empty spec");
        }
    }
}
