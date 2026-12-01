#!/usr/bin/env node
// Compare craftinator against Craft of Exile's own simulator on a beta export.
//
//   node tools/coe-reference/compare.mjs <export.json> [--coe-successes N] [--runs N]
//
// Runs Craft of Exile's simulator (run-coe.mjs) and craftinator (`coe-import` +
// `sim --json`) on the same craft, then compares, per step: how often it runs per
// completed craft, and the share of each route. Differences are flagged when they
// exceed what Craft of Exile's sample size explains (~3 standard errors).
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const args = process.argv.slice(2);
const opt = (name, def) => {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : def;
};
const file = args.find((a, i) => !a.startsWith("--") && !(i > 0 && args[i - 1].startsWith("--")));
if (!file) {
  console.error("usage: compare.mjs <beta-export.json> [--coe-successes N] [--runs N]");
  process.exit(2);
}
const root = path.join(path.dirname(new URL(import.meta.url).pathname), "../..");
const bin = opt("--bin", path.join(root, "target/release/craftinator"));
const coeSuccesses = opt("--coe-successes", "2000");
const runs = opt("--runs", "200000");

const exp = JSON.parse(fs.readFileSync(file, "utf8"));
const steps = [...exp.steps].sort((a, b) => (a.index ?? 0) - (b.index ?? 0));
// Same state naming as craftinator's importer.
const slug = (t) => t.trim().replace(/[^\p{L}\p{N}]/gu, "_").toLowerCase().replace(/^_+|_+$/g, "");
const stateOf = new Map(steps.map((s, k) => [s.id, `${k + 1}_${slug(s.title ?? "step")}`]));
const titleOf = new Map(steps.map((s) => [s.id, s.title ?? s.id]));

console.error(`Craft of Exile: simulating until ${coeSuccesses} completed crafts…`);
const coe = JSON.parse(
  execFileSync("node", [path.join(root, "tools/coe-reference/run-coe.mjs"), file, "--successes", coeSuccesses], {
    maxBuffer: 1 << 30,
  }),
).result.data;

console.error(`craftinator: importing and simulating ${runs} runs…`);
const tmp = path.join(fs.mkdtempSync(path.join(os.tmpdir(), "craftinator-cmp-")), "strategy.json");
execFileSync(bin, ["coe-import", file, "-o", tmp], { stdio: ["ignore", "ignore", "inherit"] });
const ours = JSON.parse(execFileSync(bin, ["sim", tmp, "--runs", runs, "--seed", "1", "--json"], { maxBuffer: 1 << 30 }));

const oursDone = ours.ends.filter((e) => e.label === "success").reduce((a, e) => a + e.count, 0);
const coeDone = coe.completed;
const pad = (s, n) => String(s).padEnd(n);
const num = (x, d = 3) => (x == null || !isFinite(x) ? "–" : x.toFixed(d));
let flagged = 0;
console.log(`\ncompleted crafts: Craft of Exile ${coeDone} (of ${coe.runs} runs), craftinator ${oursDone} (of ${ours.runs} runs)\n`);
console.log(pad("step / route", 44) + pad("CoE", 12) + pad("ours", 12) + "diff");
for (const s of steps) {
  const st = coe.steps[s.id];
  const name = stateOf.get(s.id);
  const edge = ours.edges[name];
  const oursRan = edge ? edge.counts.reduce((a, b) => a + b, 0) : 0;
  const coePer = st.ran / coeDone;
  const oursPer = oursRan / oursDone;
  // Runs per success are roughly geometric: relative standard error ~ 1/sqrt(successes).
  const z = Math.abs(oursPer - coePer) / Math.max(coePer / Math.sqrt(coeDone), 1e-12);
  const flag = z > 3 ? "  <-- differs" : "";
  if (flag) flagged++;
  console.log(
    pad(`${titleOf.get(s.id)}: runs per completed craft`, 44) + pad(num(coePer), 12) + pad(num(oursPer), 12) +
      `${num(((oursPer - coePer) / coePer) * 100, 1)}%${flag}`,
  );
  for (const [target, n] of Object.entries(st.routes)) {
    const ourTarget = target === "end" ? "success" : target === "start" ? "@restart" : stateOf.get(target);
    const i = edge ? edge.targets.indexOf(ourTarget) : -1;
    const oursN = i >= 0 ? edge.counts[i] : 0;
    const coeShare = st.ran ? n / st.ran : 0;
    const oursShare = oursRan ? oursN / oursRan : 0;
    const se = Math.sqrt(Math.max(coeShare * (1 - coeShare), 1e-12) / Math.max(st.ran, 1));
    const rflag = Math.abs(oursShare - coeShare) > 3 * se + 1e-9 && st.ran > 0 ? "  <-- differs" : "";
    if (rflag) flagged++;
    const label = target === "end" ? "End" : target === "start" ? "Start" : titleOf.get(target);
    console.log(
      pad(`   → ${label}`, 44) + pad(`${num(coeShare * 100, 2)}%`, 12) + pad(`${num(oursShare * 100, 2)}%`, 12) +
        `${num((oursShare - coeShare) * 100, 2)} pts${rflag}`,
    );
  }
}
console.log(flagged ? `\n${flagged} difference(s) beyond sampling noise.` : "\nNo differences beyond sampling noise.");
process.exit(flagged ? 1 : 0);
