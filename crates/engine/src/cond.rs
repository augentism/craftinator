//! Condition language used by strategies (transition guards) and calc targets.
//!
//! JSON shape (externally tagged, one key per object):
//!
//! ```json
//! {"all": [C, ...]}                    every sub-condition holds
//! {"any": [C, ...]}                    at least one holds
//! {"not": C}
//! {"count": {"of": [C, ...], "min": 2, "max": 3}}   how many sub-conditions hold
//! {"has": MATCH}                       at least one mod matches
//! {"count_mods": {"match": MATCH, "min": 2}}         how many mods match
//! {"stat": {"id": "base_maximum_life", "min": 90}}   summed stat value over all mods
//! {"rarity": "magic"}
//! {"prefixes": {"min": 1}}  {"suffixes": ...}  {"open_prefixes": ...}
//! {"open_suffixes": ...}    {"open_affixes": ...}   {"total_mods": ...}
//! {"ref": "name"}                      a named condition from "defs"
//! {"always": true}
//! ```
//!
//! MATCH: `{"id", "group", "type", "affix", "text", "tier": RANGE,
//!          "values": {"<stat id>": RANGE}, "fractured": bool, "essence": bool}` – all
//!          optional,
//! all given fields must match. `text` is a case-insensitive substring of the
//! mod text. RANGE is `{"min": x, "max": y}` (both inclusive, both optional).

use crate::item::{Item, Rarity, RolledMod};
use crate::pool::Pool;
use anyhow::{anyhow, bail, Result};
use craft_data::{Affix, Db};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Range {
    pub min: Option<f64>,
    pub max: Option<f64>,
}

impl Range {
    #[inline]
    pub fn contains(&self, v: f64) -> bool {
        self.min.is_none_or(|m| v >= m) && self.max.is_none_or(|m| v <= m)
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModMatch {
    pub id: Option<String>,
    pub group: Option<String>,
    #[serde(rename = "type")]
    pub mod_type: Option<String>,
    pub affix: Option<Affix>,
    pub text: Option<String>,
    pub tier: Option<Range>,
    /// `true`: only essence-only mods (mods only essences add on this item; their tiers
    /// count among themselves, T1 = the best essence). `false`: exclude them.
    pub essence: Option<bool>,
    #[serde(default)]
    pub values: BTreeMap<String, Range>,
    pub fractured: Option<bool>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CountSpec {
    pub of: Vec<Cond>,
    pub min: Option<u32>,
    pub max: Option<u32>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CountModsSpec {
    #[serde(rename = "match")]
    pub matcher: ModMatch,
    pub min: Option<u32>,
    pub max: Option<u32>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatSpec {
    pub id: String,
    pub min: Option<f64>,
    pub max: Option<f64>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cond {
    All(Vec<Cond>),
    Any(Vec<Cond>),
    Not(Box<Cond>),
    Count(CountSpec),
    Has(ModMatch),
    CountMods(CountModsSpec),
    Stat(StatSpec),
    Rarity(Rarity),
    Prefixes(Range),
    Suffixes(Range),
    OpenPrefixes(Range),
    OpenSuffixes(Range),
    /// Open prefixes + open suffixes.
    OpenAffixes(Range),
    TotalMods(Range),
    Ref(String),
    Always(bool),
}

// ------------------------------------------------------------ compiled form

/// A `ModMatch` resolved against one pool.
#[derive(Clone, Debug)]
pub struct Matcher {
    /// Static part (id/group/type/affix/text/tier/has-stats) per pool mod.
    pub ok: Vec<bool>,
    /// Rolled-value constraints: (db stat id, range).
    pub values: Vec<(u32, Range)>,
    pub fractured: Option<bool>,
}

impl Matcher {
    #[inline]
    pub fn matches(&self, pool: &Pool, m: &RolledMod) -> bool {
        if !self.ok[m.pm as usize] {
            return false;
        }
        if let Some(f) = self.fractured {
            if m.fractured != f {
                return false;
            }
        }
        let pm = &pool.mods[m.pm as usize];
        self.values.iter().all(|(stat, r)| match pm.stat_slot(*stat) {
            Some(s) => r.contains(m.values[s] as f64),
            None => false,
        })
    }

    #[inline]
    pub fn count(&self, pool: &Pool, item: &Item) -> u32 {
        item.mods().iter().filter(|m| self.matches(pool, m)).count() as u32
    }
}

#[derive(Clone, Debug)]
pub enum CCond {
    Const(bool),
    All(Vec<CCond>),
    Any(Vec<CCond>),
    Not(Box<CCond>),
    Count { of: Vec<CCond>, min: u32, max: u32 },
    Mods { m: Matcher, min: u32, max: u32 },
    Stat { stat: u32, range: Range },
    Rarity(Rarity),
    Prefixes(Range),
    Suffixes(Range),
    OpenPrefixes(Range),
    OpenSuffixes(Range),
    OpenAffixes(Range),
    TotalMods(Range),
}

impl CCond {
    pub fn eval(&self, pool: &Pool, item: &Item) -> bool {
        match self {
            CCond::Const(b) => *b,
            CCond::All(v) => v.iter().all(|c| c.eval(pool, item)),
            CCond::Any(v) => v.iter().any(|c| c.eval(pool, item)),
            CCond::Not(c) => !c.eval(pool, item),
            CCond::Count { of, min, max } => {
                let n = of.iter().filter(|c| c.eval(pool, item)).count() as u32;
                n >= *min && n <= *max
            }
            CCond::Mods { m, min, max } => {
                let n = m.count(pool, item);
                n >= *min && n <= *max
            }
            CCond::Stat { stat, range } => {
                let mut sum = 0i64;
                for m in item.mods() {
                    if let Some(s) = pool.mods[m.pm as usize].stat_slot(*stat) {
                        sum += m.values[s] as i64;
                    }
                }
                range.contains(sum as f64)
            }
            CCond::Rarity(r) => item.rarity == *r,
            CCond::Prefixes(r) => r.contains(item.n_prefix as f64),
            CCond::Suffixes(r) => r.contains(item.n_suffix as f64),
            CCond::OpenPrefixes(r) => r.contains(item.open_prefixes(pool) as f64),
            CCond::OpenSuffixes(r) => r.contains(item.open_suffixes(pool) as f64),
            CCond::OpenAffixes(r) => r.contains((item.open_prefixes(pool) + item.open_suffixes(pool)) as f64),
            CCond::TotalMods(r) => r.contains(item.len() as f64),
        }
    }

    pub fn visit_matchers<'a>(&'a self, f: &mut impl FnMut(&'a Matcher)) {
        match self {
            CCond::All(v) | CCond::Any(v) | CCond::Count { of: v, .. } => {
                v.iter().for_each(|c| c.visit_matchers(f))
            }
            CCond::Not(c) => c.visit_matchers(f),
            CCond::Mods { m, .. } => f(m),
            _ => {}
        }
    }

    pub fn uses_stat_sum(&self) -> bool {
        match self {
            CCond::All(v) | CCond::Any(v) | CCond::Count { of: v, .. } => v.iter().any(|c| c.uses_stat_sum()),
            CCond::Not(c) => c.uses_stat_sum(),
            CCond::Stat { .. } => true,
            _ => false,
        }
    }
}

pub struct CondCompiler<'a> {
    db: &'a Db,
    pool: &'a Pool,
    defs: &'a HashMap<String, Cond>,
    pub warnings: Vec<String>,
    stack: Vec<String>,
}

fn count_bounds(min: Option<u32>, max: Option<u32>, default_min: u32) -> (u32, u32) {
    (min.unwrap_or(default_min), max.unwrap_or(u32::MAX))
}

impl<'a> CondCompiler<'a> {
    pub fn new(db: &'a Db, pool: &'a Pool, defs: &'a HashMap<String, Cond>) -> Self {
        CondCompiler { db, pool, defs, warnings: Vec::new(), stack: Vec::new() }
    }

    pub fn compile(&mut self, c: &Cond) -> Result<CCond> {
        Ok(match c {
            Cond::Always(b) => CCond::Const(*b),
            Cond::All(v) => CCond::All(v.iter().map(|c| self.compile(c)).collect::<Result<_>>()?),
            Cond::Any(v) => CCond::Any(v.iter().map(|c| self.compile(c)).collect::<Result<_>>()?),
            Cond::Not(c) => CCond::Not(Box::new(self.compile(c)?)),
            Cond::Count(s) => {
                if s.min.is_none() && s.max.is_none() {
                    bail!("`count` needs `min` and/or `max`");
                }
                let (min, max) = count_bounds(s.min, s.max, 0);
                CCond::Count { of: s.of.iter().map(|c| self.compile(c)).collect::<Result<_>>()?, min, max }
            }
            Cond::Has(mm) => CCond::Mods { m: self.matcher(mm)?, min: 1, max: u32::MAX },
            Cond::CountMods(s) => {
                let (min, max) = count_bounds(s.min, s.max, 1);
                CCond::Mods { m: self.matcher(&s.matcher)?, min, max }
            }
            Cond::Stat(s) => CCond::Stat {
                stat: self.db.stats.get(&s.id).ok_or_else(|| anyhow!("unknown stat id '{}'", s.id))?,
                range: Range { min: s.min, max: s.max },
            },
            Cond::Rarity(r) => CCond::Rarity(*r),
            Cond::Prefixes(r) => CCond::Prefixes(*r),
            Cond::Suffixes(r) => CCond::Suffixes(*r),
            Cond::OpenPrefixes(r) => CCond::OpenPrefixes(*r),
            Cond::OpenSuffixes(r) => CCond::OpenSuffixes(*r),
            Cond::OpenAffixes(r) => CCond::OpenAffixes(*r),
            Cond::TotalMods(r) => CCond::TotalMods(*r),
            Cond::Ref(name) => {
                if self.stack.contains(name) {
                    bail!("condition '{name}' refers to itself ({} -> {name})", self.stack.join(" -> "));
                }
                let def = self.defs.get(name).ok_or_else(|| anyhow!("unknown condition ref '{name}'"))?;
                self.stack.push(name.clone());
                let r = self.compile(def);
                self.stack.pop();
                r.map_err(|e| anyhow!("in def '{name}': {e}"))?
            }
        })
    }

    fn matcher(&mut self, mm: &ModMatch) -> Result<Matcher> {
        let db = self.db;
        if let Some(id) = &mm.id {
            if !db.mod_index.contains_key(id) {
                bail!("unknown mod id '{id}'");
            }
        }
        let group = mm
            .group
            .as_ref()
            .map(|g| db.groups.get(g).ok_or_else(|| anyhow!("unknown mod group '{g}'")))
            .transpose()?;
        let mod_type = mm
            .mod_type
            .as_ref()
            .map(|t| db.types.get(t).ok_or_else(|| anyhow!("unknown mod type '{t}'")))
            .transpose()?;
        let text = mm.text.as_ref().map(|t| t.to_lowercase());
        let values: Vec<(u32, Range)> = mm
            .values
            .iter()
            .map(|(k, r)| db.stats.get(k).map(|s| (s, *r)).ok_or_else(|| anyhow!("unknown stat id '{k}'")))
            .collect::<Result<_>>()?;

        let ok: Vec<bool> = self
            .pool
            .mods
            .iter()
            .map(|pm| {
                let d = &db.mods[pm.def as usize];
                mm.id.as_ref().is_none_or(|id| &d.id == id)
                    && group.is_none_or(|g| d.groups.contains(&g))
                    && mod_type.is_none_or(|t| d.mod_type == t)
                    && mm.affix.is_none_or(|a| d.affix == a)
                    && text.as_ref().is_none_or(|t| d.text.to_lowercase().contains(t.as_str()))
                    && mm.essence.is_none_or(|e| pm.essence_only() == e)
                    && mm.tier.is_none_or(|r| (pm.ladder || mm.essence == Some(true)) && r.contains(pm.tier as f64))
                    && values.iter().all(|(s, _)| pm.stat_slot(*s).is_some())
            })
            .collect();
        if !ok.iter().any(|&b| b) {
            self.warnings.push(format!("mod matcher {} matches no mod that can roll on this item", describe(mm)));
        }
        Ok(Matcher { ok, values, fractured: mm.fractured })
    }
}

fn describe(mm: &ModMatch) -> String {
    let mut parts = Vec::new();
    if let Some(v) = &mm.id {
        parts.push(format!("id={v}"));
    }
    if let Some(v) = &mm.group {
        parts.push(format!("group={v}"));
    }
    if let Some(v) = &mm.mod_type {
        parts.push(format!("type={v}"));
    }
    if let Some(v) = &mm.affix {
        parts.push(format!("affix={v}"));
    }
    if let Some(v) = &mm.text {
        parts.push(format!("text~\"{v}\""));
    }
    if let Some(r) = &mm.tier {
        parts.push(format!("tier={:?}..{:?}", r.min, r.max));
    }
    if let Some(e) = mm.essence {
        parts.push(format!("essence={e}"));
    }
    format!("{{{}}}", parts.join(", "))
}
