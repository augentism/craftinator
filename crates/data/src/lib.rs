//! Loads RePoE (repoe-fork) JSON exports into compact, interned tables.
//!
//! Only what crafting needs is kept: prefix/suffix mods, base items and the
//! per-item-class influence tags. Everything is sorted by id so that loading is
//! deterministic (important for reproducible seeded simulations).

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::str::FromStr;

/// String <-> dense id table.
#[derive(Debug, Default, Clone)]
pub struct Interner {
    names: Vec<String>,
    map: HashMap<String, u32>,
}

impl Interner {
    pub fn intern(&mut self, s: &str) -> u32 {
        if let Some(&i) = self.map.get(s) {
            return i;
        }
        let i = self.names.len() as u32;
        self.names.push(s.to_string());
        self.map.insert(s.to_string(), i);
        i
    }
    pub fn get(&self, s: &str) -> Option<u32> {
        self.map.get(s).copied()
    }
    pub fn name(&self, id: u32) -> &str {
        &self.names[id as usize]
    }
    pub fn len(&self) -> usize {
        self.names.len()
    }
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Affix {
    Prefix,
    Suffix,
}

impl fmt::Display for Affix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Affix::Prefix => "prefix",
            Affix::Suffix => "suffix",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Influence {
    Shaper,
    Elder,
    Crusader,
    Hunter,
    Redeemer,
    Warlord,
}

impl Influence {
    pub const ALL: [Influence; 6] = [
        Influence::Shaper,
        Influence::Elder,
        Influence::Crusader,
        Influence::Hunter,
        Influence::Redeemer,
        Influence::Warlord,
    ];

    /// Suffix of the item-class influence tag in RePoE (e.g. `helmet_basilisk`).
    fn tag_suffix(self) -> &'static str {
        match self {
            Influence::Shaper => "_shaper",
            Influence::Elder => "_elder",
            Influence::Crusader => "_crusader",
            Influence::Hunter => "_basilisk",
            Influence::Redeemer => "_eyrie",
            Influence::Warlord => "_adjudicator",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Influence::Shaper => "shaper",
            Influence::Elder => "elder",
            Influence::Crusader => "crusader",
            Influence::Hunter => "hunter",
            Influence::Redeemer => "redeemer",
            Influence::Warlord => "warlord",
        }
    }
}

impl FromStr for Influence {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "shaper" => Influence::Shaper,
            "elder" => Influence::Elder,
            "crusader" => Influence::Crusader,
            "hunter" | "basilisk" => Influence::Hunter,
            "redeemer" | "eyrie" => Influence::Redeemer,
            "warlord" | "adjudicator" => Influence::Warlord,
            _ => return Err(format!("unknown influence '{s}'")),
        })
    }
}

impl<'de> Deserialize<'de> for Influence {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct StatRange {
    pub stat: u32,
    pub min: i32,
    pub max: i32,
}

#[derive(Debug, Clone)]
pub struct ModDef {
    pub id: String,
    pub name: String,
    pub text: String,
    pub domain: u32,
    pub affix: Affix,
    pub groups: Vec<u32>,
    pub mod_type: u32,
    pub level: u32,
    /// (tag, weight) in priority order: the first tag the item has decides.
    pub spawn: Vec<(u32, u32)>,
    /// (tag, multiplier percent) in priority order.
    pub gen: Vec<(u32, u32)>,
    pub adds_tags: Vec<u32>,
    pub implicit_tags: Vec<u32>,
    pub stats: Vec<StatRange>,
    pub essence_only: bool,
}

#[derive(Debug, Clone)]
pub struct BaseDef {
    pub id: String,
    pub name: String,
    pub item_class: String,
    pub domain: u32,
    pub tags: Vec<u32>,
    pub drop_level: u32,
    pub released: bool,
    /// Stats of the base's implicit mods (RePoE `implicits`), e.g. a Simplex Amulet's
    /// `local_maximum_prefixes_allowed_+` = -2. Implicit mods aren't in `Db::mods`.
    pub implicit_stats: Vec<(String, i32)>,
}

#[derive(Debug, Default)]
pub struct Db {
    pub version: String,
    pub tags: Interner,
    pub groups: Interner,
    pub types: Interner,
    pub stats: Interner,
    pub domains: Interner,
    pub mods: Vec<ModDef>,
    pub mod_index: HashMap<String, u32>,
    pub bases: Vec<BaseDef>,
    /// item class -> (influence, tag)
    pub influence_tags: HashMap<String, Vec<(Influence, u32)>>,
    /// Cluster jewel enchants, by base item name (e.g. "Large Cluster Jewel").
    pub clusters: HashMap<String, Vec<ClusterSkill>>,
    /// Crafting bench options that add an explicit mod.
    pub bench: Vec<BenchCraft>,
    /// Cost of the bench option that removes crafted mods, and the classes it applies to.
    pub bench_remove: Option<BenchCraft>,
    /// Essences (RePoE `essences.json`), by tier within each type.
    pub essences: Vec<Essence>,
    /// Fossils (RePoE `fossils.json`).
    pub fossils: Vec<Fossil>,
}

// ---------------------------------------------------------------- raw JSON

#[derive(Deserialize)]
struct RawWeight {
    tag: String,
    weight: u32,
}

#[derive(Deserialize)]
struct RawStat {
    id: String,
    min: f64,
    max: f64,
}

#[derive(Deserialize)]
struct RawMod {
    #[serde(default)]
    domain: String,
    #[serde(default)]
    generation_type: String,
    #[serde(default)]
    generation_weights: Vec<RawWeight>,
    #[serde(default)]
    groups: Vec<String>,
    #[serde(default)]
    adds_tags: Vec<String>,
    #[serde(default)]
    implicit_tags: Vec<String>,
    #[serde(default)]
    is_essence_only: bool,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    required_level: u32,
    #[serde(default)]
    spawn_weights: Vec<RawWeight>,
    #[serde(default)]
    stats: Vec<RawStat>,
    #[serde(default)]
    text: Option<String>,
    #[serde(rename = "type", default)]
    mod_type: String,
}

#[derive(Deserialize)]
struct RawBase {
    #[serde(default)]
    domain: String,
    #[serde(default)]
    item_class: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    release_state: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    drop_level: u32,
    #[serde(default)]
    implicits: Vec<String>,
}

#[derive(Deserialize)]
struct RawClass {
    #[serde(default)]
    influence_tags: Option<Vec<String>>,
}

impl Db {
    /// Load from a RePoE `data/` directory (e.g. `repoe/data`).
    pub fn load(dir: &Path) -> Result<Db> {
        let read = |f: &str| {
            let p = dir.join(f);
            std::fs::read_to_string(&p).with_context(|| format!("reading {}", p.display()))
        };
        let version = dir
            .parent()
            .and_then(|p| std::fs::read_to_string(p.join("version.txt")).ok())
            .unwrap_or_default();
        let mut db =
            Db::from_json(&read("mods.json")?, &read("base_items.json")?, &read("item_classes.json")?, version.trim())?;
        // Optional: older checkouts may not have it.
        if let Ok(text) = std::fs::read_to_string(dir.join("cluster_jewels.json")) {
            db.load_clusters(&text)?;
        }
        if let Ok(text) = std::fs::read_to_string(dir.join("crafting_bench_options.json")) {
            db.load_bench(&text)?;
        }
        if let Ok(text) = std::fs::read_to_string(dir.join("essences.json")) {
            db.load_essences(&text)?;
        }
        if let Ok(text) = std::fs::read_to_string(dir.join("fossils.json")) {
            db.load_fossils(&text)?;
        }
        Ok(db)
    }

    /// Build from JSON strings (usable from WASM where there is no filesystem).
    pub fn from_json(mods: &str, bases: &str, classes: &str, version: &str) -> Result<Db> {
        let mut db = Db { version: version.to_string(), ..Default::default() };

        let raw_mods: HashMap<String, RawMod> = serde_json::from_str(mods).context("parsing mods.json")?;
        let mut ids: Vec<&String> = raw_mods.keys().collect();
        ids.sort();
        for id in ids {
            let r = &raw_mods[id];
            let affix = match r.generation_type.as_str() {
                "prefix" => Affix::Prefix,
                "suffix" => Affix::Suffix,
                _ => continue,
            };
            let mut tag = |s: &str| db.tags.intern(s);
            let spawn = r.spawn_weights.iter().map(|w| (tag(&w.tag), w.weight)).collect();
            let gen = r.generation_weights.iter().map(|w| (tag(&w.tag), w.weight)).collect();
            let adds_tags = r.adds_tags.iter().map(|t| tag(t)).collect();
            let implicit_tags = r.implicit_tags.iter().map(|t| tag(t)).collect();
            let stats = r
                .stats
                .iter()
                .map(|s| {
                    let (a, b) = (s.min.round() as i32, s.max.round() as i32);
                    StatRange { stat: db.stats.intern(&s.id), min: a.min(b), max: a.max(b) }
                })
                .collect();
            let def = ModDef {
                id: id.clone(),
                name: r.name.clone().unwrap_or_default(),
                text: r.text.clone().unwrap_or_default(),
                domain: db.domains.intern(&r.domain),
                affix,
                groups: r.groups.iter().map(|g| db.groups.intern(g)).collect(),
                mod_type: db.types.intern(&r.mod_type),
                level: r.required_level,
                spawn,
                gen,
                adds_tags,
                implicit_tags,
                stats,
                essence_only: r.is_essence_only,
            };
            db.mod_index.insert(def.id.clone(), db.mods.len() as u32);
            db.mods.push(def);
        }

        let raw_bases: HashMap<String, RawBase> = serde_json::from_str(bases).context("parsing base_items.json")?;
        let mut ids: Vec<&String> = raw_bases.keys().collect();
        ids.sort();
        for id in ids {
            let r = &raw_bases[id];
            if r.name.is_empty() {
                continue;
            }
            db.bases.push(BaseDef {
                id: id.clone(),
                name: r.name.clone(),
                item_class: r.item_class.clone(),
                domain: db.domains.intern(&r.domain),
                tags: r.tags.iter().map(|t| db.tags.intern(t)).collect(),
                drop_level: r.drop_level,
                released: r.release_state == "released",
                implicit_stats: r
                    .implicits
                    .iter()
                    .filter_map(|m| raw_mods.get(m))
                    .flat_map(|m| m.stats.iter().map(|s| (s.id.clone(), s.min as i32)))
                    .collect(),
            });
        }

        let raw_classes: HashMap<String, RawClass> =
            serde_json::from_str(classes).context("parsing item_classes.json")?;
        for (class, rc) in raw_classes {
            let mut v = Vec::new();
            for t in rc.influence_tags.unwrap_or_default() {
                if let Some(inf) = Influence::ALL.iter().find(|i| t.ends_with(i.tag_suffix())) {
                    v.push((*inf, db.tags.intern(&t)));
                }
            }
            if !v.is_empty() {
                db.influence_tags.insert(class, v);
            }
        }
        Ok(db)
    }

    /// Load `cluster_jewels.json` (enchant passive skills per cluster size).
    pub fn load_clusters(&mut self, json: &str) -> Result<()> {
        let raw: HashMap<String, RawCluster> = serde_json::from_str(json).context("parsing cluster_jewels.json")?;
        for c in raw.into_values() {
            let skills = c
                .passive_skills
                .into_iter()
                .map(|s| ClusterSkill {
                    tag: self.tags.intern(&s.tag),
                    id: s.id,
                    name: s.name,
                    text: s.stat_text.join(" / "),
                })
                .collect();
            self.clusters.insert(c.name, skills);
        }
        Ok(())
    }

    pub fn influence_tag(&self, item_class: &str, inf: Influence) -> Option<u32> {
        self.influence_tags.get(item_class)?.iter().find(|(i, _)| *i == inf).map(|x| x.1)
    }

    /// Find a base by exact (case-insensitive) name or metadata id. Prefers released bases.
    pub fn find_base(&self, name: &str) -> Result<usize> {
        let lname = name.to_lowercase();
        let mut hits: Vec<usize> = (0..self.bases.len())
            .filter(|&i| self.bases[i].name.to_lowercase() == lname || self.bases[i].id == name)
            .collect();
        hits.sort_by_key(|&i| !self.bases[i].released);
        if let Some(&i) = hits.first() {
            return Ok(i);
        }
        let sugg: Vec<&str> = self
            .bases
            .iter()
            .filter(|b| b.released && b.name.to_lowercase().contains(&lname))
            .take(8)
            .map(|b| b.name.as_str())
            .collect();
        if sugg.is_empty() {
            bail!("unknown base item '{name}' (try `craftinator bases <text>`)");
        }
        bail!("unknown base item '{name}'. Did you mean: {}", sugg.join(", "))
    }
}

/// A cluster jewel enchant ("Added Small Passive Skills grant: ...").
#[derive(Debug, Clone)]
pub struct ClusterSkill {
    /// e.g. `affliction_maximum_life`
    pub id: String,
    /// e.g. `Life`
    pub name: String,
    pub text: String,
    /// Item tag the enchant adds; cluster notables spawn on these.
    pub tag: u32,
}

#[derive(Deserialize)]
struct RawClusterSkill {
    id: String,
    name: String,
    #[serde(default)]
    stat_text: Vec<String>,
    tag: String,
}

#[derive(Deserialize)]
struct RawCluster {
    name: String,
    #[serde(default)]
    passive_skills: Vec<RawClusterSkill>,
}

/// One crafting bench option.
#[derive(Debug, Clone)]
pub struct BenchCraft {
    /// Index into `Db::mods` of the mod it adds (unused for the remove option).
    pub def: u32,
    pub item_classes: Vec<String>,
    /// (currency name, amount), e.g. ("Divine Orb", 2).
    pub cost: Vec<(String, u32)>,
}

#[derive(Deserialize)]
struct RawBenchActions {
    #[serde(default)]
    add_explicit_mod: Option<String>,
    #[serde(default)]
    remove_crafted_mods: Option<bool>,
}

#[derive(Deserialize)]
struct RawBench {
    actions: RawBenchActions,
    #[serde(default)]
    cost: HashMap<String, u32>,
    #[serde(default)]
    item_classes: Vec<String>,
}

impl Db {
    /// Load `crafting_bench_options.json`: mod crafts and the remove-crafted-mods option.
    pub fn load_bench(&mut self, json: &str) -> Result<()> {
        let raw: Vec<RawBench> = serde_json::from_str(json).context("parsing crafting_bench_options.json")?;
        let names: HashMap<&str, &str> = self.bases.iter().map(|b| (b.id.as_str(), b.name.as_str())).collect();
        let mut bench = Vec::new();
        let mut remove = None;
        for r in raw {
            let mut cost: Vec<(String, u32)> = r
                .cost
                .iter()
                .map(|(id, &n)| (names.get(id.as_str()).map_or_else(|| id.clone(), |s| s.to_string()), n))
                .collect();
            cost.sort();
            if r.actions.remove_crafted_mods == Some(true) {
                remove = Some(BenchCraft { def: u32::MAX, item_classes: r.item_classes, cost });
            } else if let Some(id) = r.actions.add_explicit_mod {
                if let Some(&def) = self.mod_index.get(&id) {
                    bench.push(BenchCraft { def, item_classes: r.item_classes, cost });
                }
            }
        }
        self.bench = bench;
        self.bench_remove = remove;
        Ok(())
    }
}

/// One essence: the mod it forces, per item class.
#[derive(Debug, Clone)]
pub struct Essence {
    /// Metadata id, e.g. `Metadata/Items/Currency/CurrencyEssenceGreed5`.
    pub id: String,
    /// e.g. "Screaming Essence of Greed".
    pub name: String,
    pub level: u32,
    /// Corruption-only essences (Hysteria, Insanity, ...).
    pub corruption_only: bool,
    /// item class -> index into `Db::mods`.
    pub mods: HashMap<String, u32>,
}

/// One fossil's effect on mod weights and its special behaviour.
#[derive(Debug, Clone)]
pub struct Fossil {
    pub id: String,
    /// e.g. "Pristine Fossil".
    pub name: String,
    /// (tag, weight percent): e.g. life ×1000 = 10× as likely.
    pub positive: Vec<(u32, u32)>,
    pub negative: Vec<(u32, u32)>,
    pub descriptions: Vec<String>,
    /// Effects beyond tag weights (forced/added mods, corrupted essences, ...),
    /// which aren't modelled yet; `None` = fully supported.
    pub unsupported: Option<String>,
    /// Sanctified: higher-level tiers are more likely.
    pub sanctified: bool,
    /// Opulent: mods without tags can't roll (RePoE only has this as the "NoTagless"
    /// description; Craft of Exile weights tag -1 by 0).
    pub no_tagless: bool,
}

#[derive(Deserialize)]
struct RawEssenceType {
    #[serde(default)]
    is_corruption_only: bool,
}

#[derive(Deserialize)]
struct RawEssence {
    name: String,
    #[serde(default)]
    level: u32,
    #[serde(default)]
    mods: HashMap<String, Option<String>>,
    #[serde(rename = "type")]
    kind: RawEssenceType,
}

#[derive(Deserialize)]
struct RawFossilWeight {
    tag: String,
    weight: u32,
}

#[derive(Deserialize)]
struct RawFossil {
    name: String,
    #[serde(default)]
    positive_mod_weights: Vec<RawFossilWeight>,
    #[serde(default)]
    negative_mod_weights: Vec<RawFossilWeight>,
    #[serde(default)]
    descriptions: HashMap<String, String>,
    #[serde(default)]
    added_mods: Vec<String>,
    #[serde(default)]
    forced_mods: Vec<String>,
    #[serde(default)]
    corrupted_essence_chance: u32,
    #[serde(default)]
    rolls_lucky: bool,
    #[serde(default)]
    mirrors: bool,
    #[serde(default)]
    sell_price_mods: Vec<String>,
    #[serde(default)]
    allowed_tags: Vec<String>,
    #[serde(default)]
    forbidden_tags: Vec<String>,
}

impl Db {
    pub fn load_essences(&mut self, json: &str) -> Result<()> {
        let raw: HashMap<String, RawEssence> = serde_json::from_str(json).context("parsing essences.json")?;
        let mut out: Vec<Essence> = raw
            .into_iter()
            .map(|(id, r)| Essence {
                mods: r
                    .mods
                    .iter()
                    .filter_map(|(c, m)| Some((c.clone(), *self.mod_index.get(m.as_deref()?)?)))
                    .collect(),
                id,
                name: r.name,
                level: r.level,
                corruption_only: r.kind.is_corruption_only,
            })
            .collect();
        out.sort_by(|a, b| a.name.rsplit(" of ").next().cmp(&b.name.rsplit(" of ").next()).then(a.level.cmp(&b.level)));
        self.essences = out;
        Ok(())
    }

    pub fn load_fossils(&mut self, json: &str) -> Result<()> {
        let raw: HashMap<String, RawFossil> = serde_json::from_str(json).context("parsing fossils.json")?;
        let mut out = Vec::new();
        for (id, r) in raw {
            if r.name.is_empty() {
                continue;
            }
            let mut why = Vec::new();
            if !r.forced_mods.is_empty() {
                why.push("adds a forced mod");
            }
            if !r.added_mods.is_empty() {
                why.push("adds extra mods to the pool");
            }
            if r.corrupted_essence_chance > 0 {
                why.push("can add corrupted essence mods");
            }
            if !r.sell_price_mods.is_empty() {
                why.push("adds a sell-price mod");
            }
            if r.mirrors {
                why.push("mirrors");
            }
            if !r.allowed_tags.is_empty() || !r.forbidden_tags.is_empty() {
                why.push("is limited to some bases");
            }
            let tags = |v: &[RawFossilWeight], db: &mut Db| v.iter().map(|w| (db.tags.intern(&w.tag), w.weight)).collect();
            let positive = tags(&r.positive_mod_weights, self);
            let negative = tags(&r.negative_mod_weights, self);
            if r.positive_mod_weights.is_empty() && r.negative_mod_weights.is_empty() && !r.rolls_lucky && why.is_empty() {
                why.push("fractures a mod");
            }
            let no_tagless = r.descriptions.contains_key("NoTagless");
            let mut descriptions: Vec<String> = r.descriptions.into_values().collect();
            descriptions.sort();
            out.push(Fossil {
                id,
                name: r.name,
                positive,
                negative,
                descriptions,
                unsupported: (!why.is_empty()).then(|| why.join(", ")),
                sanctified: r.rolls_lucky,
                no_tagless,
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        self.fossils = out;
        Ok(())
    }

    /// Find a fossil by name ("Pristine Fossil" or "Pristine", case-insensitive).
    pub fn find_fossil(&self, name: &str) -> Option<usize> {
        let n = name.trim().to_lowercase();
        let n = n.strip_suffix(" fossil").unwrap_or(&n);
        self.fossils.iter().position(|f| f.name.to_lowercase().strip_suffix(" fossil") == Some(n))
    }
}
