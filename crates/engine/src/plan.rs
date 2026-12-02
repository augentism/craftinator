//! Recipe planner: given an item and an "at least N of these mods" target, write the
//! usual crafting recipes as strategies, price each one with exact EV and rank them.
//!
//! Recipe families (each with a few variants):
//! * **Alteration**: transmute, alt until the magic item has enough target mods
//!   (optionally augmenting when one target is in and a missing one could fill the open
//!   side). Targets beyond what a magic item holds: regal, optionally exalt the last missing
//!   mod, and on a miss either scour and start over or use a fresh base.
//! * **Chaos**: alchemy, chaos until done (optionally exalting the last missing mod).
//! * **Harvest**: transmute, then Reforge `<type>` until done, for each harvest type a
//!   target mod carries (optionally exalting the last missing mod).
//!
//! The planner works on strategy JSON so its output can be saved and edited like any
//! hand-made strategy. This is the start of an optimizer: the variants are fixed recipe
//! shapes, ranked by EV, not a search over every possible policy.

use crate::action::{Action, HarvestType};
use crate::cond::{CCond, Cond, CondCompiler};
use crate::ev;
use crate::pool::Pool;
use crate::strategy::{ItemSpec, RunEnd, Strategy, StrategyFile};
use anyhow::{anyhow, bail, Context, Result};
use craft_data::{Affix, Db};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::HashMap;

/// What to plan for.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanRequest {
    /// The base (rarity and non-fractured mods are ignored: recipes start from a normal item).
    pub item: Value,
    /// `{"count": {"of": [...], "min": N}}`: at least N of these conditions.
    pub target: Value,
    /// Prices to rank by (action name -> chaos). Generated strategies don't embed them,
    /// so saved recipes keep following market prices; unknown names are ignored.
    #[serde(default)]
    pub prices: HashMap<String, f64>,
    #[serde(default)]
    pub base_cost: f64,
    #[serde(default)]
    pub rules: Option<Value>,
    #[serde(default)]
    pub max_steps: Option<u32>,
}

/// One generated recipe.
#[derive(Clone, Debug)]
pub struct Variant {
    pub id: String,
    pub family: &'static str,
    pub title: String,
    pub description: String,
    pub strategy: Value,
}

/// A recipe priced by EV.
#[derive(Clone, Debug)]
pub struct Evaluated {
    /// Probability a run ends in "success" (the rest are dead ends, e.g. an action that
    /// can't be used).
    pub success: f64,
    /// Expected cost (or currency count without prices) per success.
    pub cost_per_success: f64,
    /// Expected uses of each action per success (name, count).
    pub used: Vec<(String, f64)>,
    pub mean_bases: f64,
    /// Actions used but priced at 0 while other prices are set.
    pub unpriced: Vec<String>,
    pub approximate: bool,
    pub notes: Vec<String>,
    pub nodes: usize,
}

/// Where each target can land, and which harvest types roll it.
struct TargetInfo {
    /// Per target: can roll as a prefix / as a suffix.
    sides: Vec<(bool, bool)>,
    /// Harvest types carried by any mod some target matches.
    harvest: u16,
}

/// The recipes for `req`, best first after `evaluate_all`.
pub fn variants(db: &Db, req: &PlanRequest) -> Result<Vec<Variant>> {
    let (of, need) = parse_target(&req.target)?;
    let mut item: Value = req.item.clone();
    let obj = item.as_object_mut().ok_or_else(|| anyhow!("item must be an object"))?;
    obj.insert("rarity".into(), json!("normal"));
    if let Some(Value::Array(mods)) = obj.get_mut("mods") {
        mods.retain(|m| m["fractured"].as_bool() == Some(true));
    }
    let spec: ItemSpec = serde_json::from_value(item.clone()).context("item")?;
    let rules = match &req.rules {
        Some(r) => serde_json::from_value(r.clone()).context("rules")?,
        None => Default::default(),
    };
    let pool = spec.build_pool(db, rules)?;
    let info = target_info(db, &pool, &of)?;

    let magic_cap = (pool.magic_max_prefix + pool.magic_max_suffix) as u32;
    let rare_cap = (pool.max_prefix + pool.max_suffix) as u32;
    if need > rare_cap {
        bail!("{need} target mods can't fit: this item holds at most {rare_cap} mods");
    }
    let g = need.min(magic_cap);

    let b = Builder { of: &of, info: &info, need, req, item: &item };
    let mut out = Vec::new();

    // Alteration family.
    for aug in [false, true] {
        if need <= magic_cap {
            out.push(b.alt_recipe(g, aug, None));
        } else {
            for exalt in [false, true] {
                for scour in [true, false] {
                    out.push(b.alt_recipe(g, aug, Some((exalt, scour))));
                }
            }
        }
    }
    // Chaos family.
    for exalt in [false, true] {
        if exalt && need < 2 {
            continue;
        }
        out.push(b.reroll_recipe(None, exalt));
    }
    // Harvest family.
    for t in HarvestType::ALL {
        if info.harvest & t.bit() == 0 {
            continue;
        }
        for exalt in [false, true] {
            if exalt && need < 2 {
                continue;
            }
            out.push(b.reroll_recipe(Some(t), exalt));
        }
    }
    Ok(out)
}

/// Price one recipe with exact EV.
pub fn evaluate(db: &Db, v: &Variant, prices: &HashMap<String, f64>) -> Result<Evaluated> {
    let mut f: StrategyFile = serde_json::from_value(v.strategy.clone()).context("generated strategy")?;
    f.prices = prices
        .iter()
        .filter(|(k, _)| k.parse::<Action>().is_ok())
        .map(|(k, v)| (k.clone(), *v))
        .collect();
    let s = Strategy::compile(db, &f)?;
    let rep = ev::analyze(&s)?;
    let success = rep.prob(&RunEnd::Outcome(s.outcomes.iter().position(|o| o == "success").unwrap_or(0) as u16));
    if success <= 0.0 {
        bail!("never succeeds");
    }
    let used: Vec<(String, f64)> = Action::all()
        .filter(|a| rep.used[a.index()] > 1e-12)
        .map(|a| (s.action_name(a), rep.used[a.index()] / success))
        .collect();
    let unpriced = if s.has_prices {
        Action::all()
            .filter(|a| rep.used[a.index()] > 1e-12 && s.prices[a.index()] <= 0.0)
            .map(|a| s.action_name(a))
            .collect()
    } else {
        Vec::new()
    };
    Ok(Evaluated {
        success,
        cost_per_success: rep.cost_per_run(&s) / success,
        used,
        mean_bases: (1.0 + rep.restarts) / success,
        unpriced,
        approximate: rep.approximate,
        notes: rep.notes,
        nodes: rep.nodes,
    })
}

/// Price every recipe and sort: working ones by cost per success, failures last.
pub fn evaluate_all(db: &Db, vs: Vec<Variant>, prices: &HashMap<String, f64>) -> Vec<(Variant, Result<Evaluated>)> {
    let mut out: Vec<(Variant, Result<Evaluated>)> = vs
        .into_iter()
        .map(|v| {
            let e = evaluate(db, &v, prices);
            (v, e)
        })
        .collect();
    sort_results(&mut out);
    out
}

/// Sort by cost per success (failures last).
pub fn sort_results(out: &mut [(Variant, Result<Evaluated>)]) {
    out.sort_by(|a, b| match (&a.1, &b.1) {
        (Ok(x), Ok(y)) => x.cost_per_success.total_cmp(&y.cost_per_success),
        (Ok(_), Err(_)) => std::cmp::Ordering::Less,
        (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
        _ => std::cmp::Ordering::Equal,
    });
}

fn parse_target(t: &Value) -> Result<(Vec<Value>, u32)> {
    let c = t
        .get("count")
        .ok_or_else(|| anyhow!("the target must be an \"at least N of\" (count) block"))?;
    let of = c["of"].as_array().cloned().unwrap_or_default();
    if of.is_empty() {
        bail!("the target lists no mods");
    }
    let need = c["min"].as_u64().ok_or_else(|| anyhow!("the target needs a minimum (at least N)"))? as u32;
    if need == 0 {
        bail!("the target's minimum must be at least 1");
    }
    if need as usize > of.len() {
        bail!("the target asks for {need} of only {} mods", of.len());
    }
    Ok((of, need))
}

fn target_info(db: &Db, pool: &Pool, of: &[Value]) -> Result<TargetInfo> {
    let defs = HashMap::new();
    let mut cc = CondCompiler::new(db, pool, &defs);
    let mut sides = Vec::new();
    let mut harvest = 0u16;
    for (k, t) in of.iter().enumerate() {
        let c: Cond = serde_json::from_value(t.clone()).with_context(|| format!("target mod #{}", k + 1))?;
        let cc = cc.compile(&c).with_context(|| format!("target mod #{}", k + 1))?;
        let (mut p, mut s, mut any) = (false, false, false);
        let mut h = 0u16;
        cc.visit_matchers(&mut |m| {
            for i in 0..pool.n_rollable {
                if m.ok[i] {
                    any = true;
                    match pool.mods[i].affix {
                        Affix::Prefix => p = true,
                        Affix::Suffix => s = true,
                    }
                    h |= pool.mods[i].htags;
                }
            }
        });
        if !any && matches!(cc, CCond::Mods { .. }) {
            bail!("target mod #{} can't roll on this item (base, item level, influence or enchant?)", k + 1);
        }
        if !any {
            (p, s) = (true, true);
        }
        sides.push((p, s));
        // A harvest type helps only if it covers this target.
        harvest |= h;
    }
    Ok(TargetInfo { sides, harvest })
}

struct Builder<'a> {
    of: &'a [Value],
    info: &'a TargetInfo,
    need: u32,
    req: &'a PlanRequest,
    item: &'a Value,
}

impl Builder<'_> {
    fn hits(&self, k: u32) -> Value {
        json!({ "count": { "of": self.of, "min": k } })
    }

    /// Some missing target could still roll into an open slot.
    fn missing_fits(&self) -> Value {
        let any: Vec<Value> = self
            .of
            .iter()
            .zip(&self.info.sides)
            .map(|(t, &(p, s))| {
                let open = match (p, s) {
                    (true, false) => json!({ "open_prefixes": { "min": 1 } }),
                    (false, true) => json!({ "open_suffixes": { "min": 1 } }),
                    _ => json!({ "open_affixes": { "min": 1 } }),
                };
                json!({ "all": [{ "not": t }, open] })
            })
            .collect();
        json!({ "any": any })
    }

    /// Exalt when exactly the last target is missing and it can fit.
    fn exalt_when(&self) -> Value {
        json!({ "all": [self.hits(self.need - 1), self.missing_fits()] })
    }

    fn strategy(&self, start: &str, states: Vec<(&str, Value)>, title: &str, description: &str) -> Value {
        // No node positions: the editor lays the flowchart out when it loads it.
        let mut st = Map::new();
        for (name, v) in states {
            st.insert(name.into(), v);
        }
        let mut f = json!({
            "item": self.item,
            "base_cost": self.req.base_cost,
            "max_steps": self.req.max_steps.unwrap_or(1_000_000),
            "start": start,
            "states": st,
            "ui": { "template": { "title": format!("{}: {title}", self.item["base"].as_str().unwrap_or("item")), "description": description } },
        });
        if let Some(r) = &self.req.rules {
            f["rules"] = r.clone();
        }
        f
    }

    /// Transmute/alt (+aug) until `g` targets on the magic item; then, if more are needed,
    /// regal (+exalt), and on a miss scour or start over on a fresh base.
    fn alt_recipe(&self, g: u32, aug: bool, rare: Option<(bool, bool)>) -> Variant {
        let next = if rare.is_some() { "regal" } else { "done" };
        let mut magic_tr = vec![json!({ "if": self.hits(g), "goto": next })];
        if aug {
            magic_tr.push(json!({
                "if": { "all": [self.hits(g.saturating_sub(1)), { "rarity": "magic" }, self.missing_fits()] },
                "goto": "aug"
            }));
        }
        magic_tr.push(json!({ "goto": "alt" }));
        let mut states = vec![
            ("transmute", json!({ "do": ["transmutation"], "transitions": magic_tr })),
            ("alt", json!({ "do": ["alteration"], "transitions": magic_tr })),
        ];
        if aug {
            states.push((
                "aug",
                json!({ "do": ["augmentation"], "transitions": [
                    { "if": self.hits(g), "goto": next }, { "goto": "alt" } ] }),
            ));
        }
        let mut id = format!("alt{}", if aug { "-aug" } else { "" });
        let mut title = format!("Alt{}", if aug { " + aug" } else { " spam" });
        let mut desc = format!(
            "Transmute, then alteration until the magic item has {g} of the target mods{}.",
            if aug { ", augmenting when one is in and a missing one could fill the open side" } else { "" }
        );
        if let Some((exalt, scour)) = rare {
            let miss = if scour { "scour" } else { "@restart" };
            let mut rare_tr = vec![json!({ "if": self.hits(self.need), "goto": "done" })];
            if exalt {
                rare_tr.push(json!({ "if": self.exalt_when(), "goto": "exalt" }));
            }
            rare_tr.push(json!({ "goto": miss }));
            states.push(("regal", json!({ "do": ["regal"], "transitions": rare_tr })));
            if exalt {
                states.push(("exalt", json!({ "do": ["exalted"], "transitions": rare_tr })));
            }
            if scour {
                states.push(("scour", json!({ "do": ["scouring"], "transitions": [{ "goto": "transmute" }] })));
            }
            id += &format!("-regal{}-{}", if exalt { "-exalt" } else { "" }, if scour { "scour" } else { "newbase" });
            title += &format!(
                " → regal{}, {}",
                if exalt { " + exalt" } else { "" },
                if scour { "scour on miss" } else { "new base on miss" }
            );
            desc += &format!(
                " Regal{}; if it still lacks {} target mods, {}.",
                if exalt { ", exalting while only the last one is missing and it fits" } else { "" },
                self.need,
                if scour { "scour and start over" } else { "start over on a fresh base" }
            );
        }
        states.push(("done", json!({ "outcome": "success" })));
        Variant { id, family: "alteration", strategy: self.strategy("transmute", states, &title, &desc), title, description: desc }
    }

    /// Reroll a rare (chaos, or a harvest reforge) until done, optionally exalting the last
    /// missing target.
    fn reroll_recipe(&self, harvest: Option<HarvestType>, exalt: bool) -> Variant {
        let (first, first_do, roll, roll_label, id) = match harvest {
            None => ("alch", "alchemy", "chaos".to_string(), "Chaos".to_string(), "chaos".to_string()),
            Some(t) => (
                "transmute",
                "transmutation",
                format!("harvest_reforge_{}", t.key()),
                format!("Reforge {}", t.label()),
                format!("harvest-{}", t.key()),
            ),
        };
        let state = if harvest.is_some() { "reforge" } else { "chaos" };
        let mut tr = vec![json!({ "if": self.hits(self.need), "goto": "done" })];
        if exalt {
            tr.push(json!({ "if": self.exalt_when(), "goto": "exalt" }));
        }
        tr.push(json!({ "goto": state }));
        let first_tr = if harvest.is_some() { vec![json!({ "goto": state })] } else { tr.clone() };
        let mut states = vec![
            (first, json!({ "do": [first_do], "transitions": first_tr })),
            (state, json!({ "do": [roll], "transitions": tr })),
        ];
        if exalt {
            states.push(("exalt", json!({ "do": ["exalted"], "transitions": tr })));
        }
        states.push(("done", json!({ "outcome": "success" })));
        let title = format!("{roll_label} spam{}", if exalt { " + exalt" } else { "" });
        let desc = format!(
            "{} then {} until {} target mods{}.",
            if harvest.is_some() { "Transmute," } else { "Alchemy," },
            roll_label.to_lowercase(),
            self.need,
            if exalt { ", exalting while only the last one is missing and it fits" } else { "" }
        );
        Variant {
            id: format!("{id}{}", if exalt { "-exalt" } else { "" }),
            family: if harvest.is_some() { "harvest" } else { "chaos" },
            strategy: self.strategy(first, states, &title, &desc),
            title,
            description: desc,
        }
    }
}
