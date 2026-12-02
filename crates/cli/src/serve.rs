//! `craftinator serve`: local web UI (strategy flowchart editor) backed by the
//! native multi-threaded engine.

use anyhow::{anyhow, bail, Context, Result};
use craft_data::{Affix, Db, Influence};
use craft_engine::action::{Action, N_ACTIONS};
use craft_engine::display::item_block;
use craft_engine::pool::Pool;
use craft_engine::rules::Rules;
use craft_engine::strategy::{RunEnd, Strategy, StrategyFile};
use serde::Deserialize;
use serde_json::{json, Value};
use tiny_http::{Header, Method, Response, Server};

const INDEX_HTML: &str = include_str!("../web/index.html");
/// Starter strategies shown in the UI's template picker (also usable with `sim`).
pub const TEMPLATES: [(&str, &str); 13] = [
    ("flask-alt-aug", include_str!("../../../examples/flask-alt-aug.json")),
    ("flask-alt-spam", include_str!("../../../examples/flask-alt-spam.json")),
    ("helmet-alt-regal", include_str!("../../../examples/helmet-alt-regal.json")),
    ("chaos-spam-ring", include_str!("../../../examples/chaos-spam-ring.json")),
    ("alch-scour-ring", include_str!("../../../examples/alch-scour-ring.json")),
    ("cluster-alt-notable", include_str!("../../../examples/cluster-alt-notable.json")),
    ("harvest-reforge-ring", include_str!("../../../examples/harvest-reforge-ring.json")),
    ("bench-lock-chaos-ring", include_str!("../../../examples/bench-lock-chaos-ring.json")),
    ("essence-spam-ring", include_str!("../../../examples/essence-spam-ring.json")),
    ("fossil-ring", include_str!("../../../examples/fossil-ring.json")),
    ("planned-cluster-life-str", include_str!("../../../examples/planned-cluster-life-str.json")),
    ("planned-cobalt-crit", include_str!("../../../examples/planned-cobalt-crit.json")),
    ("planned-abyss-life-crit", include_str!("../../../examples/planned-abyss-life-crit.json")),
];

fn templates() -> Result<Value> {
    let mut out = Vec::new();
    for (id, text) in TEMPLATES {
        let mut strategy: Value = serde_json::from_str(text).with_context(|| format!("template {id}"))?;
        let meta = strategy["ui"]["template"].take();
        if let Some(ui) = strategy["ui"].as_object_mut() {
            ui.remove("template");
        }
        out.push(json!({
            "id": id,
            "title": meta["title"].as_str().unwrap_or(id),
            "description": meta["description"].as_str().unwrap_or(""),
            "base": strategy["item"]["base"],
            "strategy": strategy,
        }));
    }
    Ok(Value::Array(out))
}

const CRAFTABLE_DOMAINS: [&str; 5] = ["item", "flask", "jewel", "abyss_jewel", "affliction_jewel"];

pub fn serve(
    db: &Db,
    addr: &str,
    coe_path: &std::path::Path,
    store: &crate::store::Store,
    prices: &crate::prices::PriceStore,
) -> Result<()> {
    let mut coe: Option<crate::coe::CoeData> = None;
    let server = Server::http(addr).map_err(|e| anyhow!("cannot listen on {addr}: {e}"))?;
    eprintln!("craftinator UI running at http://{addr}  (Ctrl+C to stop)");
    eprintln!("saved strategies: {}", store.dir().display());
    match prices.load() {
        Value::Null => eprintln!("prices: none cached yet (use the poe.ninja button)"),
        p => eprintln!("prices: poe.ninja {} from {}", p["league"].as_str().unwrap_or("?"), prices.path().display()),
    }
    // The simulation in progress (one at a time), for /api/sim/progress and /api/sim/stop.
    let running: std::sync::Mutex<Option<(std::sync::Arc<craft_sim::Control>, u64)>> = std::sync::Mutex::new(None);
    // Simulations run on their own thread so progress and stop requests still get answers.
    std::thread::scope(|scope| {
    for mut req in server.incoming_requests() {
        let url = req.url().to_string();
        let (path, query) = url.split_once('?').unwrap_or((url.as_str(), ""));
        let mut body = String::new();
        if *req.method() == Method::Post {
            if let Err(e) = req.as_reader().read_to_string(&mut body) {
                eprintln!("read error: {e}");
                continue;
            }
        }
        if path.starts_with("/api/") {
            if let Err(why) = request_allowed(&req, addr) {
                let body = json!({ "error": why }).to_string();
                let _ = req.respond(Response::from_string(body).with_status_code(403).with_header(header("application/json")));
                continue;
            }
        }
        let res: Result<Value> = match (req.method(), path) {
            (Method::Get, "/") | (Method::Get, "/index.html") => {
                let r = Response::from_string(INDEX_HTML).with_header(header("text/html; charset=utf-8"));
                let _ = req.respond(r);
                continue;
            }
            (Method::Get, "/api/bases") => Ok(bases(db, &query_param(query, "q").unwrap_or_default(), query_param(query, "all").is_some())),
            (Method::Post, "/api/pool") => guarded(|| pool_info(db, &body)),
            (Method::Post, "/api/sim") => {
                // A new simulation replaces any still running.
                let ctl = std::sync::Arc::new(craft_sim::Control::default());
                {
                    let mut cur = running.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some((old, _)) = cur.take() {
                        old.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    let runs = serde_json::from_str::<Value>(&body).ok().and_then(|v| v["runs"].as_u64()).unwrap_or(0);
                    *cur = Some((ctl.clone(), runs));
                }
                let running = &running;
                scope.spawn(move || {
                    let res = guarded(|| sim(db, &body, &ctl));
                    let mut cur = running.lock().unwrap_or_else(|e| e.into_inner());
                    if cur.as_ref().is_some_and(|(c, _)| std::sync::Arc::ptr_eq(c, &ctl)) {
                        *cur = None;
                    }
                    drop(cur);
                    let (code, v) = match res {
                        Ok(v) => (200, v),
                        Err(e) => (400, json!({ "error": format!("{e:#}") })),
                    };
                    let _ = req.respond(
                        Response::from_string(v.to_string()).with_status_code(code).with_header(header("application/json")),
                    );
                });
                continue;
            }
            (Method::Get, "/api/sim/progress") => {
                let cur = running.lock().unwrap_or_else(|e| e.into_inner());
                Ok(match cur.as_ref() {
                    Some((c, runs)) => json!({
                        "running": true,
                        "runs": runs,
                        "done": c.done.load(std::sync::atomic::Ordering::Relaxed),
                        "step_limited": c.step_limited.load(std::sync::atomic::Ordering::Relaxed),
                    }),
                    None => json!({ "running": false }),
                })
            }
            (Method::Post, "/api/sim/stop") => {
                let cur = running.lock().unwrap_or_else(|e| e.into_inner());
                if let Some((c, _)) = cur.as_ref() {
                    *c.stopped.lock().unwrap_or_else(|e| e.into_inner()) = Some("stopped by you".into());
                    c.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                Ok(json!({ "ok": true }))
            }
            (Method::Post, "/api/ev") => guarded(|| ev(db, &body)),
            (Method::Post, "/api/plan") => guarded(|| plan(db, &body)),
            (Method::Post, "/api/check_cond") => guarded(|| check_cond(db, &body)),
            (Method::Post, "/api/import_coe") => (|| -> Result<Value> {
                let v: Value = serde_json::from_str(&body).context("not valid JSON")?;
                let imp = if crate::coe::is_v2(&v) {
                    crate::coe::import_v2(db, &body)?
                } else {
                    if coe.is_none() {
                        coe = Some(crate::coe::CoeData::load(coe_path)?);
                    }
                    crate::coe::import(db, coe.as_ref().unwrap(), &body)?
                };
                Ok(json!({ "strategy": imp.strategy, "notes": imp.notes }))
            })(),
            (Method::Get, "/api/templates") => templates(),
            (Method::Get, "/api/actions") => Ok(actions()),
            (Method::Get, "/api/prices") => Ok(prices.load()),
            (Method::Post, "/api/prices/refresh") => (|| -> Result<Value> {
                let r: Value = if body.trim().is_empty() { json!({}) } else { serde_json::from_str(&body).context("bad request")? };
                prices.refresh(r["league"].as_str())
            })(),
            (Method::Get, "/api/strategies") => store.list(),
            (Method::Get, "/api/strategies/load") => query_param(query, "name")
                .ok_or_else(|| anyhow!("missing name"))
                .and_then(|n| store.load(&n))
                .map(|s| json!({ "strategy": s })),
            (Method::Post, "/api/strategies/save") => (|| -> Result<Value> {
                #[derive(Deserialize)]
                struct SaveReq {
                    name: String,
                    strategy: Value,
                    #[serde(default)]
                    overwrite: bool,
                }
                let r: SaveReq = serde_json::from_str(&body).context("bad save request")?;
                store.save(&r.name, r.strategy, r.overwrite)
            })(),
            (Method::Post, "/api/strategies/delete") => (|| -> Result<Value> {
                let r: Value = serde_json::from_str(&body).context("bad delete request")?;
                store.delete(r["name"].as_str().ok_or_else(|| anyhow!("missing name"))?)?;
                Ok(json!({ "ok": true }))
            })(),
            _ => {
                let _ = req.respond(Response::from_string("not found").with_status_code(404));
                continue;
            }
        };
        let (code, v) = match res {
            Ok(v) => (200, v),
            Err(e) => (400, json!({ "error": format!("{e:#}") })),
        };
        let r = Response::from_string(v.to_string()).with_status_code(code).with_header(header("application/json"));
        let _ = req.respond(r);
    }
    });
    Ok(())
}

fn header(ct: &str) -> Header {
    Header::from_bytes(&b"Content-Type"[..], ct.as_bytes()).expect("valid header")
}

fn query_param(q: &str, key: &str) -> Option<String> {
    q.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == key).then(|| percent_decode(v))
    })
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                let hex = |c: u8| (c as char).to_digit(16);
                match (hex(b[i + 1]), hex(b[i + 2])) {
                    (Some(h), Some(l)) => {
                        out.push((h * 16 + l) as u8);
                        i += 2;
                    }
                    _ => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Craftable released bases matching `q` (substring; 40 best), or all of them with `all`
/// (the UI fuzzy-searches that list itself).
fn bases(db: &Db, q: &str, all: bool) -> Value {
    let q = q.to_lowercase();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for b in &db.bases {
        if !b.released || !CRAFTABLE_DOMAINS.contains(&db.domains.name(b.domain)) {
            continue;
        }
        if !b.name.to_lowercase().contains(&q) || !seen.insert(b.name.clone()) {
            continue;
        }
        out.push((b.name.to_lowercase() != q, b.name.len(), json!({
            "name": b.name, "item_class": b.item_class, "drop_level": b.drop_level,
        })));
    }
    if all {
        out.sort_by(|a, b| {
            let k = |v: &Value| (v["item_class"].as_str().unwrap_or("").to_string(), v["name"].as_str().unwrap_or("").to_string());
            k(&a.2).cmp(&k(&b.2))
        });
        return Value::Array(out.into_iter().map(|x| x.2).collect());
    }
    out.sort_by_key(|(not_exact, len, _)| (*not_exact, *len));
    Value::Array(out.into_iter().take(40).map(|x| x.2).collect())
}

#[derive(Deserialize)]
struct PoolReq {
    base: String,
    #[serde(default = "d86")]
    ilvl: u32,
    #[serde(default)]
    influences: Vec<Influence>,
    #[serde(default)]
    enchant: Option<String>,
}
fn d86() -> u32 {
    86
}

fn pool_info(db: &Db, body: &str) -> Result<Value> {
    let r: PoolReq = serde_json::from_str(body).context("bad pool request")?;
    // Cluster jewels: list the enchants; without one, return just that list.
    let base_idx = db.find_base(&r.base)?;
    let enchants: Option<Vec<Value>> = db.clusters.get(&db.bases[base_idx].name).map(|v| {
        v.iter().map(|s| json!({ "id": s.id, "name": s.name, "text": s.text })).collect()
    });
    if enchants.is_some() && r.enchant.as_deref().is_none_or(str::is_empty) {
        let b = &db.bases[base_idx];
        return Ok(json!({
            "needs_enchant": true,
            "enchants": enchants,
            "base": { "name": b.name, "item_class": b.item_class, "drop_level": b.drop_level },
            "mods": [],
        }));
    }
    let pool = Pool::build(db, &r.base, r.ilvl, &r.influences, r.enchant.as_deref(), Rules::default())?;
    let base = &db.bases[pool.base];
    let w = pool.weights(0);
    let mut totals = [0u64; 2];
    let mods: Vec<Value> = pool
        .mods
        .iter()
        .enumerate()
        .map(|(i, pm)| {
            let d = &db.mods[pm.def as usize];
            totals[(pm.affix == Affix::Suffix) as usize] += w[i] as u64;
            json!({
                "id": d.id,
                "type": db.types.name(d.mod_type),
                "groups": d.groups.iter().map(|&g| db.groups.name(g)).collect::<Vec<_>>(),
                "affix": pm.affix,
                "tier": pm.tier,
                "tier_count": pm.tier_count,
                "crafted": pm.crafted,
                "rollable": pm.rollable,
                "essence": pm.essence_only(),
                "level": pm.level,
                "weight": w[i],
                "name": d.name,
                "text": d.text,
                "stats": pm.stats().iter().map(|s| json!({
                    "id": db.stats.name(s.stat), "min": s.min, "max": s.max
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    let magic_only = db.domains.name(base.domain) == "flask";
    let infl: Vec<&str> = db
        .influence_tags
        .get(&base.item_class)
        .map(|v| v.iter().map(|(i, _)| i.name()).collect())
        .unwrap_or_default();
    Ok(json!({
        "base": { "name": base.name, "item_class": base.item_class, "drop_level": base.drop_level },
        "ilvl": pool.ilvl,
        // Flasks can only be magic (1 prefix / 1 suffix).
        "magic_only": magic_only,
        "max_prefix": if magic_only { pool.magic_max_prefix } else { pool.max_prefix },
        "max_suffix": if magic_only { pool.magic_max_suffix } else { pool.max_suffix },
        "influences_allowed": infl,
        "enchants": enchants,
        "enchant": pool.enchant,
        "totals": { "prefix": totals[0], "suffix": totals[1] },
        "dyn_tags": pool.dyn_tags.iter().map(|&t| db.tags.name(t)).collect::<Vec<_>>(),
        "mods": mods,
        "bench": bench_list(db, &pool),
        "bench_remove": pool.bench_remove,
        "essences": essence_list(db, &pool),
        "fossils": db.fossils.iter().map(|f| json!({
            "name": f.name.strip_suffix(" Fossil").unwrap_or(&f.name),
            "full": f.name,
            "descriptions": f.descriptions,
            "unsupported": f.unsupported,
        })).collect::<Vec<_>>(),
    }))
}

#[derive(Deserialize)]
struct SimReq {
    strategy: StrategyFile,
    runs: u64,
    seed: Option<u64>,
}

fn sim(db: &Db, body: &str, ctl: &craft_sim::Control) -> Result<Value> {
    let r: SimReq = serde_json::from_str(body).context("invalid strategy")?;
    if r.runs == 0 || r.runs > 50_000_000 {
        bail!("runs must be between 1 and 50,000,000");
    }
    let s = Strategy::compile(db, &r.strategy)?;
    let seed = r.seed.unwrap_or_else(|| {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64)
    });
    let rep = craft_sim::simulate_with(&s, r.runs, seed, ctl, true);
    let mut total_used = [0u64; N_ACTIONS];
    for e in rep.ends.values() {
        for (a, b) in total_used.iter_mut().zip(e.used) {
            *a += b;
        }
    }
    let ends: Vec<Value> = rep
        .ends
        .iter()
        .map(|(end, e)| {
            let n = e.count.max(1) as f64;
            let cur = |per: &dyn Fn(Action) -> f64| -> Value {
                Action::all()
                    .filter(|c| total_used[c.index()] > 0)
                    .map(|c| (s.action_name(c), json!(per(c))))
                    .collect::<serde_json::Map<_, _>>()
                    .into()
            };
            json!({
                "label": s.describe_end(end),
                "kind": if matches!(end, RunEnd::Outcome(_)) { "outcome" } else { "error" },
                "count": e.count,
                "pct": 100.0 * e.count as f64 / rep.runs as f64,
                "cost_per": rep.cost_per(end),
                "mean_cost": e.mean_cost(),
                "p50": e.quantile(0.5), "p90": e.quantile(0.9), "p99": e.quantile(0.99),
                "mean_currency": cur(&|c| e.mean_used(c)),
                "currency_per_occurrence": cur(&|c| total_used[c.index()] as f64 / n),
                "mean_steps": e.steps as f64 / n,
                "mean_bases": 1.0 + e.restarts as f64 / n,
                "cost_min": e.cost_range().map(|r| r.0),
                "cost_max": e.cost_range().map(|r| r.1),
                "samples": e.samples.iter().map(|it| item_block(db, &s.pool, it)).collect::<Vec<_>>(),
                "mods": mod_distribution(db, &s.pool, &e.mod_counts, e.count),
            })
        })
        .collect();
    // Route usage per state: {state: {targets: [...], counts: [...]}}.
    let mut edges = serde_json::Map::new();
    let mut k = 0usize;
    for (state, targets) in s.edge_layout() {
        let counts: Vec<u64> = rep.edges[k..k + targets.len()].to_vec();
        k += targets.len();
        edges.insert(state, json!({ "targets": targets, "counts": counts }));
    }
    let secs = rep.elapsed.as_secs_f64();
    Ok(json!({
        "runs": rep.runs,
        "requested_runs": r.runs,
        "stopped": rep.stopped,
        "seed": rep.seed.to_string(),
        "elapsed_ms": secs * 1000.0,
        "threads": rayon::current_num_threads(),
        "runs_per_sec": rep.runs as f64 / secs.max(1e-9),
        "has_prices": s.has_prices,
        "warnings": s.warnings,
        "edges": edges,
        "ends": ends,
    }))
}

#[derive(Deserialize)]
struct CheckCondReq {
    item: PoolReq,
    cond: craft_engine::cond::Cond,
    #[serde(default)]
    defs: std::collections::HashMap<String, craft_engine::cond::Cond>,
}

/// Validate a condition against the item's mod pool (unknown types/ids/stats
/// are errors; matchers that can't match anything are warnings).
fn check_cond(db: &Db, body: &str) -> Result<Value> {
    let r: CheckCondReq = serde_json::from_str(body).context("invalid condition")?;
    let pool = Pool::build(db, &r.item.base, r.item.ilvl, &r.item.influences, r.item.enchant.as_deref(), Rules::default())?;
    let mut cc = craft_engine::cond::CondCompiler::new(db, &pool, &r.defs);
    cc.compile(&r.cond)?;
    Ok(json!({ "warnings": cc.warnings }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_engine::strategy::{Strategy, StrategyFile};

    #[test]
    fn templates_parse_and_compile() {
        let list = templates().unwrap();
        assert_eq!(list.as_array().unwrap().len(), TEMPLATES.len());
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../repoe/data");
        if !dir.exists() {
            eprintln!("repoe/data missing; skipping compile check");
            return;
        }
        let db = Db::load(&dir).unwrap();
        for t in list.as_array().unwrap() {
            assert!(!t["description"].as_str().unwrap().is_empty(), "{} has no description", t["id"]);
            let f: StrategyFile = serde_json::from_value(t["strategy"].clone()).unwrap();
            let s = Strategy::compile(&db, &f).unwrap_or_else(|e| panic!("template {}: {e:#}", t["id"]));
            assert!(s.warnings.is_empty(), "template {} warnings: {:?}", t["id"], s.warnings);
        }
    }
}

#[derive(Deserialize)]
struct EvReq {
    strategy: StrategyFile,
}

/// Exact expected values (Markov chain analysis) in the same shape as `sim`.
fn ev(db: &Db, body: &str) -> Result<Value> {
    let r: EvReq = serde_json::from_str(body).context("invalid strategy")?;
    let s = Strategy::compile(db, &r.strategy)?;
    let t0 = std::time::Instant::now();
    let rep = craft_engine::ev::analyze(&s)?;
    let per_run = rep.cost_per_run(&s);
    let ends: Vec<Value> = rep
        .ends
        .iter()
        .map(|(end, p)| {
            let per = |x: f64| if *p > 0.0 { Some(x / p) } else { None };
            let cur: serde_json::Map<String, Value> = Action::all()
                .filter(|c| rep.used[c.index()] > 0.0)
                .map(|c| (s.action_name(c), json!(per(rep.used[c.index()]))))
                .collect();
            json!({
                "label": s.describe_end(end),
                "kind": if matches!(end, RunEnd::Outcome(_)) { "outcome" } else { "error" },
                "pct": 100.0 * p,
                "cost_per": per(per_run),
                "currency_per_occurrence": cur,
            })
        })
        .collect();
    let mut edges = serde_json::Map::new();
    let mut k = 0usize;
    for (state, targets) in s.edge_layout() {
        let counts: Vec<f64> = rep.edges[k..k + targets.len()].to_vec();
        k += targets.len();
        edges.insert(state, json!({ "targets": targets, "counts": counts }));
    }
    Ok(json!({
        "nodes": rep.nodes,
        "elapsed_ms": t0.elapsed().as_secs_f64() * 1000.0,
        "approximate": rep.approximate,
        "notes": rep.notes,
        "warnings": s.warnings,
        "has_prices": s.has_prices,
        "cost_per_run": per_run,
        "steps": rep.steps,
        "mean_bases": 1.0 + rep.restarts,
        "ends": ends,
        "edges": edges,
    }))
}

/// Write and rank recipes for an "at least N of" target (see `craft_engine::plan`).
fn plan(db: &Db, body: &str) -> Result<Value> {
    use craft_engine::plan;
    let req: plan::PlanRequest = serde_json::from_str(body).context("invalid plan request")?;
    let t0 = std::time::Instant::now();
    let results = plan::evaluate_all(db, plan::variants(db, &req)?, &req.prices);
    let out: Vec<Value> = results
        .into_iter()
        .map(|(v, e)| {
            let mut j = json!({
                "id": v.id,
                "family": v.family,
                "title": v.title,
                "description": v.description,
                "strategy": v.strategy,
            });
            match e {
                Ok(e) => {
                    j["ok"] = json!(true);
                    j["cost_per_success"] = json!(e.cost_per_success);
                    j["success_pct"] = json!(100.0 * e.success);
                    j["used"] = Value::Object(e.used.into_iter().map(|(n, x)| (n, json!(x))).collect());
                    j["mean_bases"] = json!(e.mean_bases);
                    j["unpriced"] = json!(e.unpriced);
                    j["approximate"] = json!(e.approximate);
                    j["notes"] = json!(e.notes);
                }
                Err(err) => {
                    j["ok"] = json!(false);
                    j["error"] = json!(format!("{err:#}"));
                }
            }
            j
        })
        .collect();
    Ok(json!({
        "elapsed_ms": t0.elapsed().as_secs_f64() * 1000.0,
        "has_prices": !req.prices.is_empty(),
        "variants": out,
    }))
}

/// Every action the strategy editor can use: orbs and harvest crafts.
fn actions() -> Value {
    debug_assert_eq!(Action::all().count(), N_ACTIONS);
    Value::Array(
        Action::all()
            .filter(|a| !matches!(a, Action::Bench(_) | Action::Essence(_) | Action::Fossil(_)))
            .map(|a| json!({ "name": a.name(), "label": a.label(), "group": a.group(), "harvest": a.is_harvest() }))
            .collect(),
    )
}

/// Run a request handler, turning a panic into an error response so one bad
/// request can't take the whole UI server down.
fn guarded(f: impl FnOnce() -> Result<Value>) -> Result<Value> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(p) => {
            let msg = p
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| p.downcast_ref::<&str>().copied())
                .unwrap_or("unknown panic");
            Err(anyhow!("internal error (please report): {msg}"))
        }
    }
}

/// How often each mod type appears on the finished items of one outcome, with a
/// per-tier breakdown, most common first (like Craft of Exile's distribution tables).
fn mod_distribution(db: &Db, pool: &Pool, counts: &[u64], items: u64) -> Value {
    let items = items.max(1) as f64;
    /// (affix, best-tier text, total, [(tier, count)]) for one mod type.
    type Row = (Affix, String, u64, Vec<(u8, u64)>);
    let mut by_type: std::collections::BTreeMap<(String, String), Row> = std::collections::BTreeMap::new();
    for (i, &n) in counts.iter().enumerate() {
        if n == 0 {
            continue;
        }
        let pm = &pool.mods[i];
        let d = &db.mods[pm.def as usize];
        let key = (pm.affix.to_string(), db.types.name(d.mod_type).to_string());
        let e = by_type.entry(key).or_insert((pm.affix, String::new(), 0, Vec::new()));
        e.2 += n;
        e.3.push((pm.tier, n));
        if e.1.is_empty() || e.3.iter().all(|&(t, _)| t >= pm.tier) {
            e.1 = craft_engine::display::plain(&d.text);
        }
    }
    let mut rows: Vec<Value> = by_type
        .into_iter()
        .map(|((_, ty), (affix, text, total, mut tiers))| {
            tiers.sort_by_key(|t| t.0);
            json!({
                "type": ty,
                "affix": affix,
                "text": text,
                "pct": 100.0 * total as f64 / items,
                "tiers": tiers.iter().map(|&(t, n)| json!({ "tier": t, "pct": 100.0 * n as f64 / items })).collect::<Vec<_>>(),
            })
        })
        .collect();
    rows.sort_by(|a, b| b["pct"].as_f64().unwrap_or(0.0).total_cmp(&a["pct"].as_f64().unwrap_or(0.0)));
    Value::Array(rows)
}

/// Bench crafts for the item: `name` is the strategy action (`bench:<ModId>`).
fn bench_list(db: &Db, pool: &Pool) -> Value {
    let mut v: Vec<(u8, String, Value)> = pool
        .bench
        .iter()
        .map(|(pm, cost)| {
            let m = &pool.mods[*pm as usize];
            let d = &db.mods[m.def as usize];
            let text = craft_engine::display::plain(&d.text);
            let kind = if m.meta != 0 { 0 } else if m.affix == Affix::Prefix { 1 } else { 2 };
            let group = ["Bench: meta-crafts", "Bench: prefixes", "Bench: suffixes"][kind as usize];
            (kind, text.clone(), json!({
                "name": format!("bench:{}", d.id),
                "label": format!("Bench: {text}"),
                "text": text,
                "group": group,
                "affix": m.affix,
                "meta": m.meta != 0,
                "level": m.level,
                "cost": cost,
            }))
        })
        .collect();
    v.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    Value::Array(v.into_iter().map(|x| x.2).collect())
}

/// Essences usable on the item: `name` is the strategy action (`essence:<Name>`).
fn essence_list(db: &Db, pool: &Pool) -> Value {
    const TIERS: [&str; 8] = ["Whispering", "Muttering", "Weeping", "Wailing", "Screaming", "Shrieking", "Deafening", ""];
    let mut v: Vec<(usize, u32, String, Value)> = pool
        .essences
        .iter()
        .map(|&(k, pm)| {
            let e = &db.essences[k];
            let text = craft_engine::display::plain(&pool.def(db, pm).text);
            let tier = TIERS.iter().position(|t| !t.is_empty() && e.name.starts_with(t)).unwrap_or(7);
            let group = if tier == 7 { "Essences: special".to_string() } else { format!("Essences: {}", TIERS[tier]) };
            (tier, e.level, e.name.clone(), json!({
                "name": format!("essence:{}", e.name),
                "label": e.name,
                "text": text,
                "group": group,
                "affix": pool.mods[pm as usize].affix,
            }))
        })
        .collect();
    v.sort_by(|a, b| (a.0, &a.2).cmp(&(b.0, &b.2)));
    Value::Array(v.into_iter().map(|x| x.3).collect())
}

/// Only the UI itself may use the API. Other websites open in the browser could
/// otherwise delete strategies or start huge simulations:
/// * `Host` must name this server (127.0.0.1 / localhost / the bound address), which
///   stops DNS rebinding. Skipped when listening on all interfaces (0.0.0.0 / ::).
/// * `Origin`, when sent, must be this server too.
/// * POSTs must be `Content-Type: application/json`; browsers can't send that
///   cross-site without a CORS preflight, which this server never approves.
fn request_allowed(req: &tiny_http::Request, addr: &str) -> std::result::Result<(), &'static str> {
    let get = |name: &str| {
        req.headers().iter().find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name)).map(|h| h.value.as_str().to_string())
    };
    let port = addr.rsplit(':').next().unwrap_or("");
    let ip = addr.rsplit_once(':').map_or(addr, |x| x.0);
    let any_interface = ip == "0.0.0.0" || ip == "[::]" || ip == "::";
    let ours = |host: &str| {
        any_interface || host == addr || [format!("127.0.0.1:{port}"), format!("localhost:{port}"), format!("[::1]:{port}")].iter().any(|h| h == host)
    };
    match get("Host") {
        Some(h) if ours(&h) => {}
        _ => return Err("request refused: unexpected Host"),
    }
    if let Some(o) = get("Origin") {
        if !o.strip_prefix("http://").is_some_and(ours) {
            return Err("request refused: cross-site request");
        }
    }
    if *req.method() == Method::Post && !get("Content-Type").is_some_and(|c| c.to_ascii_lowercase().starts_with("application/json")) {
        return Err("request refused: POST needs Content-Type: application/json");
    }
    Ok(())
}
