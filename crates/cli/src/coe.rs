//! Import Craft of Exile (craftofexile.com) simulator exports into our
//! strategy format.
//!
//! Craft of Exile's mod and base ids are resolved with its own data file
//! (`poec_data.json`, fetched by `scripts/fetch-coe-data.sh`). Each Craft of
//! Exile modifier is matched to a RePoE mod type by affix, mod group and the
//! item levels of its tiers.
//!
//! Semantics replicated from Craft of Exile's simulator code:
//! * a step applies its method, then evaluates its filter groups;
//! * if the second group is `or`, the first group becomes `or` too;
//! * a group passes when at least `treshold` (default: all) of its conditions hold;
//! * `and` groups must all pass, `or` groups only count towards "at least one
//!   and/or group passed" (so they are irrelevant when an `and` group exists),
//!   any other group type fails the step if any of its conditions hold;
//! * a mod condition `treshold: N` means tier N or better (T1 = best);
//!   N >= the number of tiers means any tier;
//! * win/fail routes: `next`, `end`, `step` (1-based), `loop`, `restart`.

use anyhow::{anyhow, bail, Context, Result};
use craft_data::{Affix, Db, Influence};
use craft_engine::pool::Pool;
use craft_engine::rules::Rules;
use craft_engine::strategy::{Strategy, StrategyFile, RESTART_TARGET};
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

pub struct CoeData {
    bitems: HashMap<String, CoeBItem>,
    mods: HashMap<String, CoeMod>,
    /// tiers[mod id][base id] = [{ilvl, weighting, nvalues}], worst tier first.
    tiers: Value,
}

struct CoeBItem {
    name: String,
    base: String,
}

struct CoeMod {
    affix: Option<Affix>,
    groups: Vec<String>,
    name: String,
}

/// Craft of Exile stores ids sometimes as strings, sometimes as numbers.
fn id_str(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn as_u64(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64().or_else(|| n.as_f64().map(|f| f as u64)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

impl CoeData {
    pub fn load(path: &Path) -> Result<CoeData> {
        let raw = std::fs::read_to_string(path).with_context(|| {
            format!("reading Craft of Exile data {} (run scripts/fetch-coe-data.sh)", path.display())
        })?;
        let s = raw.trim();
        let s = s.strip_prefix("poecd=").unwrap_or(s).trim_end_matches(';');
        let mut v: Value = serde_json::from_str(s).context("parsing Craft of Exile poec_data.json")?;

        let mut bitems = HashMap::new();
        for b in v["bitems"]["seq"].as_array().ok_or_else(|| anyhow!("poec_data.json: no bitems"))? {
            if let (Some(id), Some(name)) = (id_str(&b["id_bitem"]), b["name_bitem"].as_str()) {
                bitems.insert(id, CoeBItem { name: name.to_string(), base: id_str(&b["id_base"]).unwrap_or_default() });
            }
        }
        let mut mods = HashMap::new();
        for m in v["modifiers"]["seq"].as_array().ok_or_else(|| anyhow!("poec_data.json: no modifiers"))? {
            let Some(id) = id_str(&m["id_modifier"]) else { continue };
            let affix = match m["affix"].as_str() {
                Some("prefix") => Some(Affix::Prefix),
                Some("suffix") => Some(Affix::Suffix),
                _ => None,
            };
            let mut groups: Vec<String> = m["modgroups"]
                .as_str()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default();
            if groups.is_empty() {
                if let Some(g) = m["modgroup"].as_str() {
                    groups.push(g.to_string());
                }
            }
            let name = m["name_modifier"].as_str().unwrap_or("").to_string();
            mods.insert(id, CoeMod { affix, groups, name });
        }
        let tiers = v["tiers"].take();
        Ok(CoeData { bitems, mods, tiers })
    }

    fn tier_levels(&self, mod_id: &str, base: &str) -> Option<Vec<u32>> {
        let list = self.tiers.get(mod_id)?.get(base)?.as_array()?;
        Some(list.iter().map(|t| as_u64(&t["ilvl"]).unwrap_or(0) as u32).collect())
    }
}

/// One RePoE mod type on our base, with all its tiers (ignoring item level).
struct OurType {
    mod_type: String,
    affix: Affix,
    groups: BTreeSet<String>,
    /// Levels, best tier first.
    levels: Vec<u32>,
    /// Mod ids, best tier first.
    ids: Vec<String>,
    words: BTreeSet<String>,
}

fn words(text: &str) -> BTreeSet<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|w| w.len() > 2)
        .map(str::to_string)
        .collect()
}

fn our_types(db: &Db, pool: &Pool) -> Vec<OurType> {
    let mut by: HashMap<(String, Affix), Vec<usize>> = HashMap::new();
    for (i, pm) in pool.mods.iter().enumerate() {
        let d = &db.mods[pm.def as usize];
        by.entry((db.types.name(d.mod_type).to_string(), pm.affix)).or_default().push(i);
    }
    by.into_iter()
        .map(|((mod_type, affix), mut v)| {
            v.sort_by_key(|&i| pool.mods[i].tier);
            let defs: Vec<_> = v.iter().map(|&i| &db.mods[pool.mods[i].def as usize]).collect();
            OurType {
                mod_type,
                affix,
                groups: defs.iter().flat_map(|d| d.groups.iter().map(|&g| db.groups.name(g).to_string())).collect(),
                levels: defs.iter().map(|d| d.level).collect(),
                ids: defs.iter().map(|d| d.id.clone()).collect(),
                words: words(&defs[0].text),
            }
        })
        .collect()
}

struct Mapped {
    ty: usize,
    coe_tiers: usize,
}

struct Ctx<'a> {
    coe: &'a CoeData,
    types: Vec<OurType>,
    base: String,
    cache: HashMap<String, Option<Mapped>>,
    notes: Vec<String>,
}

impl Ctx<'_> {
    /// Map a Craft of Exile modifier id to one of our mod types.
    fn map_mod(&mut self, id: &str) -> Option<&Mapped> {
        if !self.cache.contains_key(id) {
            let m = self.resolve(id);
            self.cache.insert(id.to_string(), m);
        }
        self.cache[id].as_ref()
    }

    fn resolve(&mut self, id: &str) -> Option<Mapped> {
        let Some(cm) = self.coe.mods.get(id) else {
            self.notes.push(format!("Craft of Exile mod {id} is not in its data file; condition dropped"));
            return None;
        };
        let Some(mut levels) = self.coe.tier_levels(id, &self.base) else {
            self.notes.push(format!("Craft of Exile mod {id} \"{}\" has no tiers for this base; condition dropped", cm.name));
            return None;
        };
        levels.sort_unstable_by(|a, b| b.cmp(a)); // best first, like ours
        let cw = words(&cm.name);
        let mut best: Option<(i64, usize)> = None;
        for (k, t) in self.types.iter().enumerate() {
            if cm.affix.is_some_and(|a| a != t.affix) {
                continue;
            }
            let group_hit = cm.groups.iter().any(|g| t.groups.contains(g));
            let same_levels = t.levels == levels;
            let common = t.levels.iter().zip(&levels).filter(|(a, b)| a == b).count() as i64;
            let text = cw.intersection(&t.words).count() as i64 * 2 - cw.symmetric_difference(&t.words).count() as i64;
            if !group_hit && !same_levels {
                continue;
            }
            let score = group_hit as i64 * 1000 + same_levels as i64 * 500 + common * 20 + text;
            if best.is_none_or(|(s, _)| score > s) {
                best = Some((score, k));
            }
        }
        let Some((_, k)) = best else {
            self.notes.push(format!("could not match Craft of Exile mod {id} \"{}\" to a RePoE mod; condition dropped", cm.name));
            return None;
        };
        let t = &self.types[k];
        let mut note = format!(
            "Craft of Exile mod {id} \"{}\" -> {} ({}, {} tiers)",
            cm.name,
            t.mod_type,
            t.affix,
            t.levels.len()
        );
        if t.levels != levels {
            note.push_str(&format!(
                " [tier levels differ: Craft of Exile {levels:?} vs RePoE {:?}; tier thresholds may be off]",
                t.levels
            ));
        }
        self.notes.push(note);
        Some(Mapped { ty: k, coe_tiers: levels.len() })
    }
}

fn range(c: &Value) -> Value {
    // Craft of Exile's checkAgainstRange treats 0/null as "no bound".
    let mut r = Map::new();
    if let Some(t) = as_u64(&c["treshold"]).filter(|&t| t > 0) {
        r.insert("min".into(), json!(t));
    }
    if let Some(m) = as_u64(&c["max"]).filter(|&m| m > 0) {
        r.insert("max".into(), json!(m));
    }
    Value::Object(r)
}

fn translate_cond(ctx: &mut Ctx, step: usize, c: &Value, value_mode: bool) -> Value {
    let id = id_str(&c["id"]).unwrap_or_default();
    if id.chars().all(|ch| ch.is_ascii_digit()) && !id.is_empty() {
        let tresh = as_u64(&c["treshold"]);
        let Some(m) = ctx.map_mod(&id) else { return json!({ "always": false }) };
        let (ty, coe_tiers) = (m.ty, m.coe_tiers);
        let t = &ctx.types[ty];
        let mut matcher = json!({ "type": t.mod_type, "affix": t.affix });
        if value_mode {
            ctx.notes.push(format!(
                "step {step}: value threshold on {} ignored (divine/value conditions are not imported yet)",
                t.mod_type
            ));
        } else if let Some(n) = tresh.filter(|&n| (n as usize) < coe_tiers) {
            matcher["tier"] = json!({ "max": n });
        }
        return json!({ "has": matcher });
    }
    let key = match id.as_str() {
        "open_prefix" => "open_prefixes",
        "open_suffix" => "open_suffixes",
        "open_affix" => "open_affixes",
        "count_prefix" => "prefixes",
        "count_suffix" => "suffixes",
        "count_affix" => "total_mods",
        other => {
            ctx.notes.push(format!("step {step}: condition \"{other}\" is not supported yet; treated as never true"));
            return json!({ "always": false });
        }
    };
    json!({ key: range(c) })
}

fn simplify_all(mut parts: Vec<Value>) -> Value {
    if parts.len() == 1 {
        parts.pop().unwrap()
    } else {
        json!({ "all": parts })
    }
}

fn translate_filters(ctx: &mut Ctx, step: usize, s: &Value, value_mode: bool) -> Value {
    if s["autopass"].as_bool() == Some(true) {
        return json!({ "always": true });
    }
    let mut groups = s["filters"].as_array().cloned().unwrap_or_default();
    if groups.len() > 1 && groups[1]["type"] == "or" {
        groups[0]["type"] = json!("or");
    }
    let (mut ands, mut ors, mut nots) = (Vec::new(), Vec::new(), Vec::new());
    for g in &groups {
        let conds: Vec<Value> = g["conds"]
            .as_array()
            .map(|v| v.iter().map(|c| translate_cond(ctx, step, c, value_mode)).collect())
            .unwrap_or_default();
        let gtype = g["type"].as_str().unwrap_or("and");
        match gtype {
            "and" | "or" => {
                let needed = as_u64(&g["treshold"]).filter(|&t| t > 0).map_or(conds.len(), |t| t as usize);
                let gc = if conds.is_empty() || needed == 0 {
                    json!({ "always": true })
                } else if needed >= conds.len() {
                    simplify_all(conds)
                } else {
                    json!({ "count": { "of": conds, "min": needed } })
                };
                if gtype == "and" {
                    ands.push(gc)
                } else {
                    ors.push(gc)
                }
            }
            other => {
                if other != "not" {
                    ctx.notes.push(format!("step {step}: group type \"{other}\" treated like NOT (as Craft of Exile does)"));
                }
                nots.extend(conds);
            }
        }
    }
    let mut parts = ands;
    if !parts.is_empty() && !ors.is_empty() {
        ctx.notes.push(format!(
            "step {step}: OR groups are ignored because an AND group exists (Craft of Exile behaves the same)"
        ));
    }
    if parts.is_empty() {
        match ors.len() {
            0 => {
                ctx.notes.push(format!("step {step}: no AND/OR conditions, so Craft of Exile never passes this step"));
                parts.push(json!({ "always": false }));
            }
            1 => parts.push(ors.pop().unwrap()),
            _ => parts.push(json!({ "any": ors })),
        }
    }
    if !nots.is_empty() {
        parts.push(json!({ "not": { "any": nots } }));
    }
    simplify_all(parts)
}

/// Returns (our currency names, state label).
fn translate_method(step: usize, s: &Value) -> Result<(Vec<&'static str>, String)> {
    let m: Vec<&str> = s["method"].as_array().map(|v| v.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
    let unsupported = || anyhow!("step {step}: method {m:?} is not supported yet (only basic currency and checks)");
    match m.first().copied() {
        Some("check") => Ok((vec![], "check".into())),
        Some("currency") => {
            if m.iter().any(|x| x.ends_with("_foulborn")) {
                return Err(unsupported());
            }
            let c = match m.get(1).copied() {
                Some("transmute") => "transmutation",
                Some("alteration") => "alteration",
                Some("augmentation") => "augmentation",
                Some("regal") => "regal",
                Some("alchemy") => "alchemy",
                Some("chaos") => "chaos",
                Some("exalted") => "exalted",
                Some("scour") => "scouring",
                Some("annul") => "annulment",
                Some("divine") => "divine",
                _ => return Err(unsupported()),
            };
            Ok((vec![c], c.into()))
        }
        _ => Err(unsupported()),
    }
}

pub struct Imported {
    pub strategy: Value,
    pub notes: Vec<String>,
}

pub fn import(db: &Db, coe: &CoeData, text: &str) -> Result<Imported> {
    let v: Value = serde_json::from_str(text).context("not valid JSON")?;
    let settings = &v["settings"];
    let steps = v["config"].as_array().ok_or_else(|| anyhow!("not a Craft of Exile export (no \"config\" steps)"))?;
    if steps.is_empty() {
        bail!("the Craft of Exile export has no steps");
    }

    let bitem_id = id_str(&settings["bitem"]).ok_or_else(|| anyhow!("export has no base item (settings.bitem)"))?;
    let bitem = coe.bitems.get(&bitem_id).ok_or_else(|| anyhow!("Craft of Exile base item {bitem_id} not found"))?;
    let coe_base = id_str(&settings["base"]).unwrap_or_else(|| bitem.base.clone());
    let ilvl = as_u64(&settings["ilvl"]).unwrap_or(86) as u32;
    let rarity = settings["rarity"].as_str().unwrap_or("normal").to_string();
    let mut notes = Vec::new();
    let mut influences = Vec::new();
    for x in settings["influences"].as_array().into_iter().flatten() {
        match x.as_str().map(|s| s.parse::<Influence>()) {
            Some(Ok(i)) => influences.push(i),
            _ => notes.push(format!("influence {x} not recognised; ignored")),
        }
    }

    // All tiers regardless of item level, for matching tier lists.
    let full = Pool::build(db, &bitem.name, 100, &influences, None, Rules::default())
        .with_context(|| format!("base \"{}\" from the export", bitem.name))?;
    let mut ctx = Ctx { coe, types: our_types(db, &full), base: coe_base, cache: HashMap::new(), notes };

    // Starting mods.
    let mut start_mods = Vec::new();
    for a in v["data"]["iaffixes"].as_array().into_iter().flatten() {
        let Some(id) = id_str(&a["id"]) else { continue };
        let Some(m) = ctx.map_mod(&id) else { continue };
        let (ty, coe_tiers) = (m.ty, m.coe_tiers);
        let tindex = as_u64(&a["tindex"]).unwrap_or(0) as usize;
        let tier = coe_tiers.saturating_sub(tindex).max(1); // index 0 = worst tier
        let t = &ctx.types[ty];
        match t.ids.get(tier - 1) {
            Some(mid) => start_mods.push(json!({ "id": mid, "fractured": as_u64(&a["frac"]) == Some(1) })),
            None => ctx.notes.push(format!("starting mod {id}: tier T{tier} not found; skipped")),
        }
    }
    if !start_mods.is_empty() {
        ctx.notes.push("starting mods imported at their maximum rolls".into());
    }

    // Steps -> states.
    let n = steps.len();
    let mut names = Vec::with_capacity(n);
    let mut methods = Vec::with_capacity(n);
    for (i, s) in steps.iter().enumerate() {
        let (cur, label) = translate_method(i + 1, s)?;
        names.push(format!("{}_{}", i + 1, label));
        methods.push(cur);
    }
    let mut states = Map::new();
    let mut uses_success = false;
    for (i, s) in steps.iter().enumerate() {
        let value_mode = methods[i].contains(&"divine");
        let cond = translate_filters(&mut ctx, i + 1, s, value_mode);
        let mut route = |kind: &str, r: &Value, ctx: &mut Ctx| -> Result<String> {
            Ok(match kind {
                "next" if i + 1 < n => names[i + 1].clone(),
                "next" | "end" => {
                    uses_success = true;
                    "success".into()
                }
                "step" => {
                    let k = as_u64(r).ok_or_else(|| anyhow!("step {}: route without a step number", i + 1))? as usize;
                    if k == 0 || k > n {
                        bail!("step {}: route to step {k}, but there are {n} steps", i + 1);
                    }
                    names[k - 1].clone()
                }
                "loop" => names[i].clone(),
                "restart" => RESTART_TARGET.into(),
                other => {
                    ctx.notes.push(format!("step {}: unknown action \"{other}\"; treated as end", i + 1));
                    uses_success = true;
                    "success".into()
                }
            })
        };
        let a = &s["actions"];
        let win = route(a["win"].as_str().unwrap_or("next"), &a["win_route"], &mut ctx)?;
        let fail = route(a["fail"].as_str().unwrap_or("loop"), &a["fail_route"], &mut ctx)?;
        let transitions = if win == fail {
            json!([{ "goto": win }])
        } else {
            json!([{ "if": cond, "goto": win }, { "goto": fail }])
        };
        let mut st = Map::new();
        if !methods[i].is_empty() {
            st.insert("do".into(), json!(methods[i]));
        }
        st.insert("transitions".into(), transitions);
        st.insert("note".into(), json!(format!("Craft of Exile step {}", i + 1)));
        states.insert(names[i].clone(), Value::Object(st));
    }
    if uses_success {
        states.insert("success".into(), json!({ "outcome": "success" }));
    }

    let mut item = json!({ "base": bitem.name, "ilvl": ilvl, "rarity": rarity });
    if !influences.is_empty() {
        item["influences"] = json!(influences.iter().map(|i| i.name()).collect::<Vec<_>>());
    }
    if !start_mods.is_empty() {
        item["mods"] = json!(start_mods);
    }
    let strategy = json!({
        "item": item,
        "start": names[0],
        "max_steps": 1_000_000,
        "states": states,
        "ui": { "imported_from": "craftofexile" },
    });

    // Validate by compiling it.
    let file: StrategyFile = serde_json::from_value(strategy.clone()).context("internal: imported strategy is invalid")?;
    let compiled = Strategy::compile(db, &file).context("imported strategy does not compile")?;
    ctx.notes.extend(compiled.warnings);
    Ok(Imported { strategy, notes: ctx.notes })
}
