#!/usr/bin/env node
// Print the zoom pushes a clip gets, computed by the composition's own
// zoomPlan/zoomTriggers (cut out of demos/shared/app-clip.html) from the
// clip's timing file. Times are footage seconds; add the title card (2.5 s)
// for video time.
//
//   skills/querymt-demo-video/scripts/zoom-plan.mjs <clip>
//
// Run from the repository root after the clip has been filmed.
import fs from "node:fs";
import path from "node:path";

const clip = process.argv[2];
if (!clip) {
  console.error("usage: zoom-plan.mjs <clip>");
  process.exit(2);
}
const out = process.env.QMT_FILM_OUT || "target/film";
const timing = path.join(out, clip, `${clip}.film.json`);
if (!fs.existsSync(timing)) {
  console.error(`no ${timing}: film the clip first (demos/film.sh ${clip})`);
  process.exit(1);
}
const template = fs.readFileSync("demos/shared/app-clip.html", "utf8");
const block = /\/\* zoomPlan:start \*\/([\s\S]*?)\/\* zoomPlan:end \*\//.exec(template);
if (!block) {
  console.error("demos/shared/app-clip.html has no zoomPlan block");
  process.exit(1);
}
const { zoomPlan, zoomTriggers } = new Function(
  `${block[1]}; return { zoomPlan, zoomTriggers };`
)();
const film = JSON.parse(fs.readFileSync(timing, "utf8"));
const f = (n) => n.toFixed(2).padStart(6);

console.log(`${clip}: ${(film.frames / film.fps).toFixed(2)} s of footage`);
// Inputs and marks, in time order.
const rows = (film.events || [])
  .filter((e) => ["click", "hover", "type", "scroll"].includes(e.kind))
  .map((e) => ({ t: e.t, kind: e.kind, what: (e.target ?? "(no target)") + (e.no_zoom ? "  (no zoom)" : "") }))
  .concat((film.marks || []).map((m) => ({ t: m.frame / film.fps, kind: "mark", what: m.name })))
  .sort((a, b) => a.t - b.t);
for (const r of rows) {
  console.log(`  ${f(r.t)} s  ${r.kind.padEnd(6)} ${r.what}`);
}
// The composition zooms only when its `zoom` variable (the clip's own, else
// the template's default) is above 1, clamped to 1..2 as it does.
function effectiveZoom() {
  let vars = {};
  const file = path.join("demos/clips", clip, "clip.json");
  if (fs.existsSync(file)) vars = JSON.parse(fs.readFileSync(file, "utf8"));
  let value = vars.zoom;
  if (value === undefined) {
    const declared = /data-composition-variables='([\s\S]*?)'/.exec(template);
    const zoomVar = declared && JSON.parse(declared[1]).find((v) => v.id === "zoom");
    value = zoomVar ? zoomVar.default : 1;
  }
  return Math.min(2, Math.max(1, Number(value) || 1));
}
const zoom = effectiveZoom();
const segs = zoom > 1 ? zoomPlan(zoomTriggers(film)) : [];
if (zoom <= 1) {
  console.log("no zoom: clip.json sets zoom to 1, the whole clip stays wide");
} else if (segs.length === 0) {
  console.log("no zoom: the whole clip stays wide");
}
segs.forEach((s, i) => {
  const at = s.points.map((p) => p.t.toFixed(2)).join(", ");
  console.log(
    `zoom ${i + 1}: push ${f(s.pushStart)}-${f(s.pushEnd)} s, hold, return ${f(s.returnStart)}-${f(s.returnEnd)} s  (triggers at ${at})`
  );
});
