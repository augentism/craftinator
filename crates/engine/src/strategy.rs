//! Strategy files: a JSON state machine over crafting actions.
//!
//! ```json
//! {
//!   "item":   { "base": "Hubris Circlet", "ilvl": 86, "influences": ["shaper"],
//!               "rarity": "normal", "mods": [{"id": "...", "fractured": true}] },
//!   "prices": { "alteration": 0.1, "augmentation": 0.05, "regal": 0.5 },
//!   "defs":   { "good": { ...condition... } },
//!   "start":  "transmute",
//!   "states": {
//!     "transmute": { "do": ["transmutation"], "transitions": [{ "goto": "check" }] },
//!     "alt":       { "do": ["alteration"],    "transitions": [{ "goto": "check" }] },
//!     "check":     { "transitions": [
//!                      { "if": {"ref": "good"}, "goto": "done" },
//!                      { "goto": "alt" } ] },
//!     "done":      { "outcome": "success" }
//!   }
//! }
//! ```
//!
//! Each time a state is entered, its `do` currencies are applied in order
//! (a state may have none: a pure "check" node). Then its transitions are
//! evaluated against the resulting item, top to bottom; the first whose `if`
//! holds (no `if` = always) decides the next state. Any number of states can
//! lead into a state and a state can lead to any number of states. States with
//! an `outcome` end the run; several states may share an outcome name.
//!
//! The special target `"@restart"` throws the item away and starts over from
//! the starting item at the `start` state (a fresh base; spent currency is kept).

use crate::cond::{CCond, Cond, CondCompiler};
use crate::action::{self, Action, N_ACTIONS};
use crate::item::{Item, Rarity, RolledMod};
use crate::pool::{Pool, MAX_STATS};
use crate::rng::Rng;
use crate::rules::Rules;
use anyhow::{anyhow, bail, Context, Result};
use craft_data::{Db, Influence};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};

fn default_ilvl() -> u32 {
    86
}
fn default_max_steps() -> u32 {
    100_000
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemSpec {
    pub base: String,
    #[serde(default = "default_ilvl")]
    pub ilvl: u32,
    #[serde(default)]
    pub influences: Vec<Influence>,
    /// Cluster jewel enchant (passive skill id or name), required for cluster jewels.
    #[serde(default)]
    pub enchant: Option<String>,
    #[serde(default)]
    pub rarity: Rarity,
    #[serde(default)]
    pub mods: Vec<StartMod>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartMod {
    pub id: String,
    #[serde(default)]
    pub fractured: bool,
    /// Rolled values; defaults to the maximum roll.
    pub values: Option<Vec<i32>>,
}

impl ItemSpec {
    pub fn build_pool(&self, db: &Db, rules: Rules) -> Result<Pool> {
        Pool::build(db, &self.base, self.ilvl, &self.influences, self.enchant.as_deref(), rules)
    }

    pub fn build_item(&self, db: &Db, pool: &Pool) -> Result<Item> {
        let mut item = Item::new(self.rarity);
        if self.mods.len() > crate::item::MAX_MODS {
            bail!("starting item has {} mods (at most {})", self.mods.len(), crate::item::MAX_MODS);
        }
        for sm in &self.mods {
            let pm = pool.lookup(db, &sm.id).ok_or_else(|| {
                anyhow!("mod '{}' cannot roll on this item (wrong base, influence or item level?)", sm.id)
            })?;
            let stats = pool.mods[pm as usize].stats();
            let mut values = [0i32; MAX_STATS];
            match &sm.values {
                Some(v) if v.len() != stats.len() => {
                    bail!("mod '{}' has {} stats but {} values were given", sm.id, stats.len(), v.len())
                }
                Some(v) => {
                    for (k, (x, s)) in v.iter().zip(stats).enumerate() {
                        if *x < s.min || *x > s.max {
                            bail!("mod '{}' value #{} is {x}, outside its range {}..{}", sm.id, k + 1, s.min, s.max);
                        }
                    }
                    values[..v.len()].copy_from_slice(v)
                }
                None => {
                    for (k, s) in stats.iter().enumerate() {
                        values[k] = s.max;
                    }
                }
            }
            if pool.mods[pm as usize].blocked_by(&item.groups) {
                bail!("mod '{}' shares a mod group with another starting mod", sm.id);
            }
            item.push(pool, RolledMod { pm, fractured: sm.fractured, values });
        }
        if item.n_prefix > item.max_prefix(pool) || item.n_suffix > item.max_suffix(pool) {
            if item.rarity == Rarity::Normal && item.mods().iter().all(|m| m.fractured) {
                // A normal item may carry fractured mods.
            } else {
                bail!(
                    "starting item has {}P/{}S but a {:?} item allows {}P/{}S",
                    item.n_prefix,
                    item.n_suffix,
                    item.rarity,
                    item.max_prefix(pool),
                    item.max_suffix(pool)
                );
            }
        }
        Ok(item)
    }
}

/// Prices by action name. `"bench:…"`, `"essence:…"` and `"fossil:…"` keys price the
/// strategy's slot actions; prices for ones it doesn't use are ignored.
pub fn parse_prices(map: &HashMap<String, f64>, slots: &SlotNames) -> Result<[f64; N_ACTIONS]> {
    let mut prices = [0.0; N_ACTIONS];
    for (k, v) in map {
        if SlotNames::is_slot_key(k) {
            if let Some(a) = slots.find(k) {
                prices[a.index()] = *v;
            }
            continue;
        }
        let c: Action = k.parse().map_err(|e: String| anyhow!(e))?;
        prices[c.index()] = *v;
    }
    Ok(prices)
}

/// Names of the per-strategy slot actions (bench crafts, essences, fossil combinations).
#[derive(Clone, Debug, Default)]
pub struct SlotNames {
    /// (action, JSON name, UI label)
    pub slots: Vec<(Action, String, String)>,
}

impl SlotNames {
    pub fn is_slot_key(k: &str) -> bool {
        k.starts_with("bench:") || k.starts_with("essence:") || k.starts_with("fossil:")
    }

    /// Comparable form of a slot name: fossil lists are order- and case-insensitive.
    pub fn normalize(k: &str) -> String {
        match k.strip_prefix("fossil:") {
            Some(list) => {
                let mut v: Vec<String> = list
                    .split('+')
                    .map(|f| {
                        let f = f.trim().to_lowercase();
                        f.strip_suffix(" fossil").unwrap_or(&f).to_string()
                    })
                    .collect();
                v.sort();
                format!("fossil:{}", v.join("+"))
            }
            None => k.to_string(),
        }
    }

    pub fn find(&self, k: &str) -> Option<Action> {
        let n = Self::normalize(k);
        self.slots.iter().find(|s| Self::normalize(&s.1) == n).map(|s| s.0)
    }

    fn get(&self, a: Action) -> Option<&(Action, String, String)> {
        self.slots.iter().find(|s| s.0 == a)
    }

    fn count(&self, f: impl Fn(Action) -> bool) -> usize {
        self.slots.iter().filter(|s| f(s.0)).count()
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StrategyFile {
    pub item: ItemSpec,
    #[serde(default)]
    pub prices: HashMap<String, f64>,
    #[serde(default)]
    pub rules: Rules,
    #[serde(default)]
    pub defs: HashMap<String, Cond>,
    pub start: String,
    #[serde(default = "default_max_steps")]
    pub max_steps: u32,
    /// Price of one base item (chaos), charged for the first base and every `@restart`.
    #[serde(default)]
    pub base_cost: f64,
    pub states: BTreeMap<String, StateSpec>,
    /// Editor metadata (node positions etc.), ignored by the engine.
    #[serde(default)]
    pub ui: Option<serde_json::Value>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateSpec {
    pub outcome: Option<String>,
    /// Actions applied, in order, every time the state is entered: action names
    /// (e.g. `"chaos"`, `"harvest_reforge_life"`) or `"bench:<ModId>"` bench crafts.
    #[serde(rename = "do", default)]
    pub actions: Vec<String>,
    #[serde(default)]
    pub transitions: Vec<TransitionSpec>,
    /// Free-form comment, ignored.
    pub note: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransitionSpec {
    #[serde(rename = "if")]
    pub cond: Option<Cond>,
    pub goto: String,
}

#[derive(Clone, Debug)]
pub(crate) enum CState {
    Terminal(u16),
    Act { actions: Vec<Action>, transitions: Vec<CTrans> },
}

#[derive(Clone, Debug)]
pub(crate) struct CTrans {
    pub(crate) cond: Option<CCond>,
    pub(crate) goto: u16,
}

/// How a run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RunEnd {
    Outcome(u16),
    StepLimit,
    NoTransition { state: u16 },
    ActionFailed { state: u16, currency: Action, reason: &'static str },
}

/// `goto` value meaning "start over with a fresh starting item".
pub const RESTART_TARGET: &str = "@restart";
pub(crate) const RESTART: u16 = u16::MAX;

#[derive(Clone, Debug)]
pub struct RunResult {
    pub end: RunEnd,
    pub used: [u32; N_ACTIONS],
    pub steps: u32,
    /// Times the run went to `@restart` (fresh bases used = restarts + 1).
    pub restarts: u32,
    pub item: Item,
}

/// A compiled, ready-to-run strategy. `Sync`, so threads can share one.
#[derive(Clone, Debug)]
pub struct Strategy {
    pub pool: Pool,
    pub start_item: Item,
    pub prices: [f64; N_ACTIONS],
    pub has_prices: bool,
    /// Names and labels of the bench / essence / fossil slots.
    pub slots: SlotNames,
    /// Price of one base item, charged once per base used.
    pub base_cost: f64,
    pub outcomes: Vec<String>,
    pub state_names: Vec<String>,
    pub warnings: Vec<String>,
    pub(crate) states: Vec<CState>,
    /// First flat edge index of each state's transitions (for route counters).
    pub(crate) edge_offsets: Vec<u32>,
    n_edges: usize,
    pub(crate) start: u16,
    max_steps: u32,
}

impl Strategy {
    pub fn from_json(db: &Db, json: &str) -> Result<Strategy> {
        let file: StrategyFile = serde_json::from_str(json).context("parsing strategy JSON")?;
        Strategy::compile(db, &file)
    }

    pub fn compile(db: &Db, f: &StrategyFile) -> Result<Strategy> {
        let mut pool = f.item.build_pool(db, f.rules.clone())?;
        let start_item = f.item.build_item(db, &pool)?;

        // Resolve action names; bench crafts, essences and fossils get pool slots.
        let mut slots = SlotNames::default();
        let mut acts: BTreeMap<&str, Vec<Action>> = BTreeMap::new();
        for (name, s) in &f.states {
            let mut v = Vec::with_capacity(s.actions.len());
            for a in &s.actions {
                let act = resolve_action(db, &mut pool, &mut slots, a).with_context(|| format!("state '{name}'"))?;
                v.push(act);
            }
            acts.insert(name, v);
        }
        let prices = parse_prices(&f.prices, &slots)?;

        let state_names: Vec<String> = f.states.keys().cloned().collect();
        if state_names.len() > u16::MAX as usize {
            bail!("too many states");
        }
        let idx = |name: &str| -> Result<u16> {
            state_names
                .iter()
                .position(|s| s == name)
                .map(|i| i as u16)
                .ok_or_else(|| anyhow!("unknown state '{name}'"))
        };

        let mut outcomes: Vec<String> = Vec::new();
        let mut states = Vec::with_capacity(state_names.len());
        let mut cc = CondCompiler::new(db, &pool, &f.defs);
        for (name, s) in &f.states {
            let st = match &s.outcome {
                Some(o) => {
                    if !s.transitions.is_empty() || !s.actions.is_empty() {
                        bail!("outcome state '{name}' cannot have actions or transitions");
                    }
                    let oi = match outcomes.iter().position(|x| x == o) {
                        Some(i) => i,
                        None => {
                            outcomes.push(o.clone());
                            outcomes.len() - 1
                        }
                    };
                    CState::Terminal(oi as u16)
                }
                None => {
                    if s.transitions.is_empty() {
                        bail!("state '{name}' needs at least one transition (or an outcome)");
                    }
                    let mut ts = Vec::new();
                    for (k, t) in s.transitions.iter().enumerate() {
                        let cond = t
                            .cond
                            .as_ref()
                            .map(|c| cc.compile(c))
                            .transpose()
                            .with_context(|| format!("state '{name}', transition #{}", k + 1))?;
                        let goto = if t.goto == RESTART_TARGET {
                            RESTART
                        } else {
                            idx(&t.goto)
                                .with_context(|| format!("state '{name}', transition #{}", k + 1))?
                        };
                        ts.push(CTrans { cond, goto });
                    }
                    if ts.iter().all(|t| t.cond.is_some()) {
                        cc.warnings.push(format!(
                            "state '{name}' has no unconditional fallback transition; runs may get stuck"
                        ));
                    }
                    CState::Act { actions: acts[name.as_str()].clone(), transitions: ts }
                }
            };
            states.push(st);
        }
        let mut edge_offsets = Vec::with_capacity(states.len());
        let mut n_edges = 0usize;
        for st in &states {
            edge_offsets.push(n_edges as u32);
            if let CState::Act { transitions, .. } = st {
                n_edges += transitions.len();
            }
        }
        let mut warnings = cc.warnings;
        if f.base_cost > 0.0 && f.prices.is_empty() {
            warnings.push(
                "base_cost is only charged when the strategy has prices; costs here count currency \
                 items, and bases used are reported separately"
                    .into(),
            );
        }
        Ok(Strategy {
            pool,
            start_item,
            prices,
            has_prices: !f.prices.is_empty(),
            slots,
            base_cost: f.base_cost.max(0.0),
            outcomes,
            start: {
                if f.start.is_empty() {
                    bail!("no start state set");
                }
                let s = idx(&f.start).context("`start`")?;
                if matches!(states[s as usize], CState::Terminal(_)) {
                    bail!("start state '{}' is an outcome; start from an action state", f.start);
                }
                s
            },
            state_names,
            warnings,
            edge_offsets,
            n_edges,
            states,
            max_steps: f.max_steps,
        })
    }

    /// Run the machine once from the starting item.
    pub fn run(&self, rng: &mut Rng) -> RunResult {
        self.run_counted(rng, None)
    }

    /// Number of transitions over all states (size of the `edges` counter slice).
    /// Steps after which a run ends as `RunEnd::StepLimit`.
    pub fn max_steps(&self) -> u32 {
        self.max_steps
    }

    pub fn n_edges(&self) -> usize {
        self.n_edges
    }

    /// For each state: (name, goto targets of its transitions in order). The
    /// flat edge index of a state's k-th transition is the running total.
    pub fn edge_layout(&self) -> Vec<(String, Vec<String>)> {
        self.states
            .iter()
            .zip(&self.state_names)
            .filter_map(|(st, name)| match st {
                CState::Act { transitions, .. } => Some((
                    name.clone(),
                    transitions
                        .iter()
                        .map(|t| {
                            if t.goto == RESTART {
                                RESTART_TARGET.to_string()
                            } else {
                                self.state_names[t.goto as usize].clone()
                            }
                        })
                        .collect(),
                )),
                CState::Terminal(_) => None,
            })
            .collect()
    }

    /// Like `run`, also counting how often each transition fires into `edges`
    /// (indexed as in `edge_layout`).
    pub fn run_counted(&self, rng: &mut Rng, mut edges: Option<&mut [u64]>) -> RunResult {
        let mut item = self.start_item;
        let mut used = [0u32; N_ACTIONS];
        let mut state = self.start;
        let mut steps = 0u32;
        let mut restarts = 0u32;
        loop {
            match &self.states[state as usize] {
                CState::Terminal(o) => return RunResult { end: RunEnd::Outcome(*o), used, steps, restarts, item },
                CState::Act { actions, transitions } => {
                    if steps >= self.max_steps {
                        return RunResult { end: RunEnd::StepLimit, used, steps, restarts, item };
                    }
                    // 1. Act on entry.
                    for &c in actions {
                        // A bench craft on an item at its crafted-mod limit removes the old one first
                        // (charged as "remove crafted mods", like Craft of Exile).
                        let replaced = matches!(c, Action::Bench(_)) && action::bench_replaces(&item);
                        if let Err(reason) = action::apply(c, &self.pool, &mut item, rng) {
                            return RunResult {
                                end: RunEnd::ActionFailed { state, currency: c, reason },
                                used,
                                steps,
                                restarts,
                                item,
                            };
                        }
                        if replaced {
                            used[Action::RemoveCrafted.index()] += 1;
                        }
                        used[c.index()] += 1;
                    }
                    steps += 1;
                    // 2. Route on the result.
                    let Some(k) =
                        transitions.iter().position(|t| t.cond.as_ref().is_none_or(|c| c.eval(&self.pool, &item)))
                    else {
                        return RunResult { end: RunEnd::NoTransition { state }, used, steps, restarts, item };
                    };
                    if let Some(e) = edges.as_deref_mut() {
                        e[self.edge_offsets[state as usize] as usize + k] += 1;
                    }
                    let t = &transitions[k];
                    if t.goto == RESTART {
                        item = self.start_item;
                        state = self.start;
                        restarts += 1;
                    } else {
                        state = t.goto;
                    }
                }
            }
        }
    }

    /// Cost of a run: priced currency plus the bases it used (if prices were
    /// given), else the number of currency items used.
    pub fn cost(&self, r: &RunResult) -> f64 {
        if self.has_prices {
            let spent: f64 = r.used.iter().zip(&self.prices).map(|(&n, &p)| n as f64 * p).sum();
            spent + self.base_cost * (1 + r.restarts) as f64
        } else {
            r.used.iter().map(|&n| n as f64).sum()
        }
    }

    pub fn describe_end(&self, e: &RunEnd) -> String {
        match e {
            RunEnd::Outcome(o) => self.outcomes[*o as usize].clone(),
            RunEnd::StepLimit => "[step limit reached]".into(),
            RunEnd::NoTransition { state } => {
                format!("[stuck: no transition matched in '{}']", self.state_names[*state as usize])
            }
            RunEnd::ActionFailed { state, currency, reason } => {
                format!("[{} failed in '{}': {reason}]", self.action_label(*currency), self.state_names[*state as usize])
            }
        }
    }
}

/// Resolve one `do` entry: an action name, or `"bench:<ModId>"` (given a slot).
fn resolve_action(db: &Db, pool: &mut Pool, slots: &mut SlotNames, a: &str) -> Result<Action> {
    if !SlotNames::is_slot_key(a) {
        let act: Action = a.parse().map_err(|e: String| anyhow!(e))?;
        if matches!(act, Action::Bench(_) | Action::Essence(_) | Action::Fossil(_)) {
            bail!("name these as \"bench:<ModId>\", \"essence:<Name>\" or \"fossil:<A>+<B>\", not '{a}'");
        }
        return Ok(act);
    }
    if let Some(act) = slots.find(a) {
        return Ok(act);
    }
    let full = |n: usize, what: &str| -> Result<()> {
        if n >= action::MAX_BENCH {
            bail!("a strategy can use at most {} different {what}", action::MAX_BENCH);
        }
        Ok(())
    };
    let (act, name, label) = if let Some(id) = a.strip_prefix("bench:") {
        let pm = pool
            .lookup(db, id)
            .filter(|pm| pool.bench.iter().any(|b| b.0 == *pm))
            .ok_or_else(|| anyhow!("'{id}' is not a bench craft for this item"))?;
        full(pool.bench_slots.len(), "bench crafts")?;
        pool.bench_slots.push(pm);
        let act = Action::Bench(pool.bench_slots.len() as u8 - 1);
        (act, a.to_string(), format!("Bench: {}", bench_text(db, pool, pm)))
    } else if let Some(n) = a.strip_prefix("essence:") {
        let &(k, pm) = pool
            .essences
            .iter()
            .find(|(k, _)| db.essences[*k].name.eq_ignore_ascii_case(n.trim()) || db.essences[*k].id == n)
            .ok_or_else(|| anyhow!("'{n}' is not an essence that can be used on this item"))?;
        full(pool.essence_slots.len(), "essences")?;
        pool.essence_slots.push((pm, db.essences[k].level >= 6));
        let act = Action::Essence(pool.essence_slots.len() as u8 - 1);
        let e = &db.essences[k];
        (act, format!("essence:{}", e.name), e.name.clone())
    } else {
        let list = a.strip_prefix("fossil:").unwrap_or_default();
        let mut idx = Vec::new();
        for f in list.split('+').filter(|f| !f.trim().is_empty()) {
            let k = db.find_fossil(f).ok_or_else(|| anyhow!("unknown fossil '{}'", f.trim()))?;
            if let Some(why) = &db.fossils[k].unsupported {
                bail!("{} isn't supported yet (it {why})", db.fossils[k].name);
            }
            if !idx.contains(&k) {
                idx.push(k);
            }
        }
        if idx.is_empty() || idx.len() > 4 {
            bail!("a resonator holds 1 to 4 fossils: '{a}'");
        }
        idx.sort_by(|x, y| db.fossils[*x].name.cmp(&db.fossils[*y].name));
        full(pool.fossil_slots.len(), "fossil combinations")?;
        pool.fossil_slots.push(fossil_weights(db, pool, &idx));
        let act = Action::Fossil(pool.fossil_slots.len() as u8 - 1);
        let short: Vec<&str> =
            idx.iter().map(|&k| db.fossils[k].name.strip_suffix(" Fossil").unwrap_or(&db.fossils[k].name)).collect();
        (act, format!("fossil:{}", short.join("+")), format!("Fossils: {}", short.join(" + ")))
    };
    slots.slots.push((act, name, label));
    Ok(act)
}

/// Per-pool-mod weight multipliers of a fossil combination (Craft of Exile's
/// `getModulationForTags`): positive tag weights add up across fossils and a mod is
/// multiplied by the sum over its tags; negative weights multiply. Sanctified makes a
/// tier's weight `w × (1 + (level − 40) / 100)`.
pub fn fossil_weights(db: &Db, pool: &Pool, fossils: &[usize]) -> Vec<f64> {
    let mut pos: HashMap<u32, f64> = HashMap::new();
    let mut neg: HashMap<u32, f64> = HashMap::new();
    let mut sanctified = false;
    let mut no_tagless = false;
    for &k in fossils {
        let f = &db.fossils[k];
        for &(t, w) in &f.positive {
            *pos.entry(t).or_insert(0.0) += w as f64 / 100.0;
        }
        for &(t, w) in &f.negative {
            *neg.entry(t).or_insert(1.0) *= w as f64 / 100.0;
        }
        sanctified |= f.sanctified;
        no_tagless |= f.no_tagless;
    }
    pool.mods
        .iter()
        .map(|pm| {
            let d = &db.mods[pm.def as usize];
            let p: f64 = d.implicit_tags.iter().filter_map(|t| pos.get(t)).sum();
            let mut m = if p > 0.0 { p } else { 1.0 };
            for t in &d.implicit_tags {
                if let Some(x) = neg.get(t) {
                    m *= x;
                }
            }
            if sanctified {
                m *= 1.0 + (pm.level as f64 - 40.0) / 100.0;
            }
            if no_tagless && d.implicit_tags.is_empty() {
                m = 0.0;
            }
            m.max(0.0)
        })
        .collect()
}

/// One-line text of a bench mod, e.g. "+(25-34) to maximum Life".
pub fn bench_text(db: &Db, pool: &Pool, pm: u16) -> String {
    crate::display::plain(&pool.def(db, pm).text)
}

impl Strategy {
    /// JSON name of an action in this strategy (bench slots as `"bench:<ModId>"`).
    pub fn action_name(&self, a: Action) -> String {
        self.slots.get(a).map_or_else(|| a.name(), |s| s.1.clone())
    }

    /// UI label of an action in this strategy.
    pub fn action_label(&self, a: Action) -> String {
        self.slots.get(a).map_or_else(|| a.label(), |s| s.2.clone())
    }

    /// How many bench crafts / essences / fossil combinations the strategy uses.
    pub fn slot_count(&self) -> usize {
        self.slots.count(|_| true)
    }
}
