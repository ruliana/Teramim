// Teramim site: tabs, copy buttons, and charts drawn from the benchmark
// baseline itself (bench.json is bench/baselines/2026-12-20-cloud-vm-4.json,
// copied by .github/workflows/pages.yml), so the numbers cannot drift.
"use strict";

// Tabs
for (const box of document.querySelectorAll("[data-tabs]")) {
  const tabs = box.querySelectorAll("[role=tab]");
  const pick = (name) => {
    for (const t of tabs) t.setAttribute("aria-selected", t.dataset.tab === name);
    for (const p of box.querySelectorAll("[data-panel]")) p.hidden = p.dataset.panel !== name;
  };
  for (const t of tabs) t.addEventListener("click", () => pick(t.dataset.tab));
}
// Preselect the install tab for the visitor's platform.
if (/Mac/.test(navigator.platform)) document.querySelector('[data-tab="macos"]').click();
else if (/aarch64|arm/i.test(navigator.platform)) document.querySelector('[data-tab="linux-arm"]').click();

// Copy buttons: copy the commands, without comments.
for (const pre of document.querySelectorAll("pre.copyable")) {
  const b = document.createElement("button");
  b.className = "copy";
  b.textContent = "Copy";
  b.addEventListener("click", async () => {
    const text = [...pre.querySelector("code").childNodes]
      .filter((n) => !(n.classList && n.classList.contains("c")))
      .map((n) => n.textContent).join("")
      .split("\n").map((l) => l.trimEnd()).filter(Boolean).join("\n");
    await navigator.clipboard.writeText(text);
    b.textContent = "Copied";
    setTimeout(() => (b.textContent = "Copy"), 1500);
  });
  pre.appendChild(b);
}

// Benchmarks
const SVG = "http://www.w3.org/2000/svg";
const el = (name, attrs, parent) => {
  const e = document.createElementNS(SVG, name);
  for (const k in attrs) e.setAttribute(k, attrs[k]);
  if (parent) parent.appendChild(e);
  return e;
};
const geo = (xs) => Math.exp(xs.reduce((s, x) => s + Math.log(x), 0) / xs.length);
const fmt = (x) => (x >= 10 ? x.toFixed(1) : x.toFixed(2)) + "x";

// "ratio" is always Guile / Teramim, so above 1 favours Teramim.
function rows(programs, set, metric) {
  return Object.entries(programs)
    .filter(([, p]) => p.set === set && p.guile.ok && p.rvm.ok)
    .map(([name, p]) => ({
      name,
      ratio: metric === "time" ? p.guile.median / p.rvm.median : p.guile.rss_kb / p.rvm.rss_kb,
      guile: metric === "time" ? p.guile.median : p.guile.rss_kb,
      rvm: metric === "time" ? p.rvm.median : p.rvm.rss_kb,
    }))
    .sort((a, b) => a.ratio - b.ratio);
}

// A log2 scale whose domain always includes 1x.
function scale(rs, top, bottom) {
  const lo = Math.min(0, Math.floor(Math.log2(rs[0].ratio)));
  const hi = Math.max(0, Math.ceil(Math.log2(rs[rs.length - 1].ratio)));
  const y = (r) => top + ((hi - Math.log2(r)) / (hi - lo || 1)) * (bottom - top);
  return { y, lo, hi };
}

function ticks(rs) {
  const box = document.getElementById("ticks");
  const h = box.clientHeight;
  const { y } = scale(rs, 0, h);
  const mid = y(1);
  box.style.setProperty("--mid", mid + "px");
  box.innerHTML = "";
  rs.forEach((r, k) => {
    const s = document.createElement("span");
    const i = document.createElement("i");
    const top = Math.min(y(r.ratio), mid), bot = Math.max(y(r.ratio), mid);
    i.style.top = top + "px";
    i.style.height = Math.max(2, bot - top) + "px";
    i.style.background = r.ratio >= 1 ? "var(--accent)" : "var(--cool)";
    i.style.setProperty("--o", r.ratio >= 1 ? "bottom" : "top");
    i.style.setProperty("--k", k);
    s.title = `${r.name}: ${fmt(r.ratio)}`;
    s.appendChild(i);
    box.appendChild(s);
  });
}

const state = { set: "A", metric: "time" };
let data = null;

function draw() {
  const rs = rows(data, state.set, state.metric);
  const plot = document.getElementById("plot");
  const tip = document.getElementById("tip");
  const W = plot.clientWidth, H = plot.clientHeight;
  const L = 44, R = 8, T = 12, B = 14;
  const { y, lo, hi } = scale(rs, T, H - B);
  const svg = el("svg", { viewBox: `0 0 ${W} ${H}`, role: "img",
    "aria-label": "Bar per program, log scale, 1x line marks parity with Guile" });
  const grid = el("g", { class: "grid" }, svg);
  for (let e = lo; e <= hi; e++) {
    const v = 2 ** e, yy = y(v);
    el("line", { x1: L, x2: W - R, y1: yy, y2: yy, class: e === 0 ? "one" : "" }, grid);
    el("text", { x: L - 8, y: yy + 4, "text-anchor": "end" }, grid).textContent =
      (v < 1 ? "1/" + 2 ** -e : v) + "x";
  }
  const step = (W - L - R) / rs.length, gap = step > 6 ? 2 : 1, mid = y(1);
  const bars = rs.map((r, k) => {
    const x = L + k * step, yy = y(r.ratio);
    return el("rect", {
      class: "bar", x: x + gap / 2, width: Math.max(1, step - gap),
      y: Math.min(yy, mid), height: Math.max(1.5, Math.abs(yy - mid)), rx: Math.min(2, step / 4),
      fill: r.ratio >= 1 ? "var(--accent)" : "var(--cool)",
    }, svg);
  });
  // Direct labels on the two extremes only; the rest are on hover.
  const best = rs[rs.length - 1], worst = rs[0];
  el("text", { class: "lbl", x: W - R - step - 4, y: y(best.ratio) + 10, "text-anchor": "end" }, svg)
    .textContent = `${best.name} ${fmt(best.ratio)}`;
  const wy = y(worst.ratio);
  el("text", { class: "lbl", x: L + step + 4, y: wy > mid ? wy - 2 : wy + 10 }, svg)
    .textContent = `${worst.name} ${fmt(worst.ratio)}`;
  // Hit targets: full-height columns, wider than the bars.
  rs.forEach((r, k) => {
    const hit = el("rect", { class: "hit", x: L + k * step, width: step, y: T, height: H - T - B }, svg);
    const show = () => {
      plot.classList.add("hovering");
      bars.forEach((b, j) => b.classList.toggle("on", j === k));
      const unit = state.metric === "time" ? (v) => v.toFixed(3) + " s" : (v) => Math.round(v / 1024) + " MB";
      const what = r.ratio >= 1
        ? (state.metric === "time" ? "faster" : "less memory")
        : (state.metric === "time" ? "slower" : "more memory");
      const factor = r.ratio >= 1 ? r.ratio : 1 / r.ratio;
      tip.innerHTML = `<b>${r.name}</b> · ${fmt(factor)} ${what}<br>Teramim ${unit(r.rvm)} · Guile ${unit(r.guile)}`;
      tip.hidden = false;
      const px = L + (k + 0.5) * step;
      const tw = tip.offsetWidth;
      tip.style.left = Math.min(Math.max(0, px - tw / 2), W - tw) + "px";
      tip.style.top = plot.offsetTop + Math.min(y(r.ratio), mid) - tip.offsetHeight - 10 + "px";
    };
    hit.addEventListener("pointerenter", show);
    hit.addEventListener("pointerdown", show);
  });
  svg.addEventListener("pointerleave", () => { plot.classList.remove("hovering"); tip.hidden = true; });
  plot.replaceChildren(svg);

  // Summary sentence
  const g = geo(rs.map((r) => r.ratio));
  const better = rs.filter((r) => r.ratio > 1).length;
  const sum = document.getElementById("chart-summary");
  sum.innerHTML = state.metric === "time"
    ? `Faster on <em>${better} of ${rs.length}</em> programs, <em>${fmt(g)}</em> by geometric mean.`
    : `Uses <span class="bad">${(1 / g).toFixed(1)}x</span> Guile's peak memory by geometric mean` +
      (better ? `; less on ${better} of ${rs.length} programs.` : `, and more on every program.`);

  // Table view
  const unitH = state.metric === "time" ? "seconds" : "MB";
  const val = state.metric === "time" ? (v) => v.toFixed(3) : (v) => (v / 1024).toFixed(1);
  document.getElementById("table").innerHTML =
    `<table><thead><tr><th>Program</th><th>Teramim (${unitH})</th><th>Guile (${unitH})</th><th>Guile / Teramim</th></tr></thead><tbody>` +
    rs.slice().reverse().map((r) =>
      `<tr><td>${r.name}</td><td>${val(r.rvm)}</td><td>${val(r.guile)}</td><td>${r.ratio.toFixed(2)}</td></tr>`).join("") +
    "</tbody></table>";
}

function stats() {
  const set = (name, v) => document.querySelectorAll(`[data-stat="${name}"]`).forEach((e) => (e.textContent = v));
  const a = rows(data, "A", "time");
  set("faster-a", a.filter((r) => r.ratio > 1).length);
  set("count-a", a.length);
  set("geo-a", fmt(geo(a.map((r) => r.ratio))));
  // Memory is shown as Teramim / Guile: how many times Guile's peak.
  set("mem-a", (1 / geo(rows(data, "A", "mem").map((r) => r.ratio))).toFixed(1) + "x");
  set("mem-b", (1 / geo(rows(data, "B", "mem").map((r) => r.ratio))).toFixed(1) + "x");
  ticks(a);
}

for (const b of document.querySelectorAll(".seg button")) {
  b.addEventListener("click", () => {
    const key = b.dataset.set ? "set" : "metric";
    state[key] = b.dataset[key];
    for (const o of b.parentElement.children) o.setAttribute("aria-pressed", o === b);
    draw();
  });
}

fetch("bench.json")
  .then((r) => r.json())
  .then((j) => {
    data = j.programs;
    stats();
    draw();
    let t;
    addEventListener("resize", () => { clearTimeout(t); t = setTimeout(() => { draw(); ticks(rows(data, "A", "time")); }, 150); });
  })
  .catch(() => {
    document.getElementById("plot").innerHTML =
      '<p>Could not load the benchmark data. The numbers are in the <a href="https://github.com/ruliana/teramim#performance">README</a>.</p>';
  });
