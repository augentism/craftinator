#!/usr/bin/env node
// Run Craft of Exile's own beta simulator headless on a beta simulator export and
// print its results as JSON. Craft of Exile's files (downloaded locally by
// scripts/fetch-coe-reference.sh, never committed) are loaded unmodified; this
// script only replicates what the browser does around them:
//
//   1. page bundle (package_poe1.js): load data, build the craftable-items index,
//      import the export (Simulation.deserialize + unlegacyfy), like the site does;
//   2. simulator worker (worker_simulator_poe1.js): run it with the same start
//      message the page posts, and collect the final "termination" message.
//
//   node tools/coe-reference/run-coe.mjs <export.json> [--successes N] [--ref DIR]
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";

const args = process.argv.slice(2);
const opt = (name, def) => {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : def;
};
const file = args.find((a, i) => !a.startsWith("--") && !(i > 0 && args[i - 1].startsWith("--")));
if (!file) {
  console.error("usage: run-coe.mjs <beta-export.json> [--successes N] [--ref DIR]");
  process.exit(2);
}
const here = path.dirname(new URL(import.meta.url).pathname);
const ref = opt("--ref", path.join(here, "../../reference/coe-beta/current"));
const successes = parseInt(opt("--successes", "2000"), 10);
if (!fs.existsSync(path.join(ref, "worker_simulator_poe1.js"))) {
  console.error(`no Craft of Exile reference in ${ref}; run scripts/fetch-coe-reference.sh`);
  process.exit(2);
}

const read = (f) => fs.readFileSync(path.join(ref, f), "utf8");
const assigned = (f) => {
  const t = read(f);
  return JSON.parse(t.slice(t.indexOf("=") + 1).trim().replace(/;\s*$/, ""));
};
const constants = JSON.parse(read("index.html").match(/id='coeConstants'[^>]*>([^<]+)</)[1]);
const lang = assigned("localization_poe1.js");
const prices = assigned("prices.js");
const freshData = () => assigned("data.js");

// Minimal browser surroundings. Craft of Exile's simulation code doesn't touch
// the DOM; these only satisfy UI classes bundled alongside it.
function makeContext() {
  const noop = () => {};
  const ctx = {
    console: { log: noop, warn: noop, error: console.error, info: noop, debug: noop },
    setTimeout, clearTimeout, setInterval, clearInterval, performance, structuredClone, TextEncoder, TextDecoder,
    constants, uilang: {},
    localStorage: { getItem: () => null, setItem: noop, removeItem: noop }, // empty store = default user settings
    document: {
      addEventListener: noop, querySelector: () => null, querySelectorAll: () => [], getElementById: () => null,
      createElement: () => ({ style: {}, classList: { add: noop, remove: noop }, setAttribute: noop, appendChild: noop }),
      body: {},
    },
    navigator: { userAgent: "node" },
    location: { search: "", href: "", hostname: "" },
  };
  ctx.window = ctx.self = ctx.globalThis = ctx;
  ctx.$ = ctx.jQuery = Object.assign(() => ({ on: noop, ready: noop, find() { return this; } }), { fn: {}, extend: Object.assign });
  return vm.createContext(ctx);
}
// What the site's "data" route does once data has loaded.
const SETUP = `coedata = d; coelang = l; coeprices = p; user.loadUserData();
  d.items.craftable = CraftingHelper.getCraftableItems(d);`;

// 1. Import the export with the page's own code.
const sim = JSON.parse(fs.readFileSync(file, "utf8"));
if (!sim.steps || !sim.startItem) {
  console.error("not a Craft of Exile beta simulator export");
  process.exit(2);
}
const page = makeContext();
vm.runInContext(read("package_poe1.js"), page, { filename: "package_poe1.js" });
const runnable = vm.runInContext(
  `(d, l, p, s) => { ${SETUP}
    // Simulator.toggle() sets these up together with its UI; build just the two pieces.
    const mm = new MethodsManager(MethodsManagerSource.SIMULATOR);
    mm.setMethodRouter(new GameMethodRouter(mm));
    mm.setAdvancedMethodRouter(new GameAdvancedMethodRouter(mm));
    Simulator = { requirements: new RequirementsManager(), methods: mm };
    methods.setMethodRouter(new GameMethodRouter(methods));
    methods.setAdvancedMethodRouter(new GameAdvancedMethodRouter(methods));
    const x = Simulation.deserialize(s, false, methods);
    x.unlegacyfy();
    return x.serialize(false); }`,
  page,
)(freshData(), lang, prices, sim);
// Run until N completed items, without storing items.
Object.assign(runnable, { generationType: "fixed", fixedType: "items", targetQuantity: successes, storeItems: false });

// 2. Run the simulator worker.
const worker = makeContext();
let result = null;
worker.postMessage = (m) => {
  if (m && m.type === "termination") result = m;
};
worker.close = () => {};
vm.runInContext(read("worker_simulator_poe1.js"), worker, { filename: "worker_simulator_poe1.js" });
const data = freshData();
vm.runInContext(`(d, l, p) => { ${SETUP} }`, worker)(data, lang, prices);

const t0 = performance.now();
await worker.onmessage({
  data: {
    constants, data, lang, prices, simulation: runnable,
    // A fresh user: softcore league, default pricing currency, no custom prices.
    league: "leagueSoftcore", defaultPricing: null, userPrices: {}, stopOnFirstSuccess: false,
  },
});
if (!result) {
  console.error("Craft of Exile's simulator did not finish");
  process.exit(1);
}
console.log(JSON.stringify({ ms: Math.round(performance.now() - t0), successes, simulation: runnable, result }, null, 1));
