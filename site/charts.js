// The charts of lab.html, debugger.html and repl.html. The numbers are of recorded runs;
// each page says when and where they were measured.
"use strict";

const NS = "http://www.w3.org/2000/svg";
const add = (parent, name, attrs, text) => {
  const e = document.createElementNS(NS, name);
  for (const k in attrs) e.setAttribute(k, attrs[k]);
  if (text !== undefined) e.textContent = text;
  parent.appendChild(e);
  return e;
};
const num = (n) => n.toLocaleString("en-US");

// A drawing in the element ID, as wide as it is; again when that changes.
function plot(id, height, label, draw) {
  const box = document.getElementById(id);
  if (!box) return () => {};
  const again = () => {
    const W = box.clientWidth;
    const H = typeof height === "function" ? height(W) : height;
    const svg = add(document.createDocumentFragment(), "svg",
      { viewBox: `0 0 ${W} ${H}`, width: W, height: H, role: "img", "aria-label": label });
    draw(svg, W, H);
    box.replaceChildren(svg);
  };
  new ResizeObserver(again).observe(box);
  return again;
}

// TIP follows the mark that the pointer is on.
function hover(mark, box, tip, html, x, y) {
  const show = () => {
    tip.innerHTML = html;
    tip.hidden = false;
    const w = tip.offsetWidth;
    tip.style.left = Math.min(Math.max(0, x - w / 2), box.clientWidth - w) + "px";
    tip.style.top = box.offsetTop + y - tip.offsetHeight - 8 + "px";
  };
  mark.addEventListener("pointerenter", show);
  mark.addEventListener("pointerdown", show);
  mark.addEventListener("pointerleave", () => (tip.hidden = true));
}

// Horizontal bars: [name, value, text, hot?]. SCALE takes a value to 0..1.
function bars(id, label, rows, scale) {
  const step = 38, narrow = 620;
  plot(id, (W) => rows.length * (W < narrow ? 50 : step) + 4, label, (svg, W) => {
    const small = W < narrow, L = small ? 0 : 300, R = 150, h = small ? 50 : step;
    rows.forEach(([name, value, text, hot], i) => {
      const y = i * h, by = small ? y + 22 : y + 9;
      add(svg, "text", small ? { x: 0, y: y + 14, class: "name" } : { x: L - 14, y: y + 23, "text-anchor": "end", class: "name" }, name);
      const w = Math.max(3, scale(value) * (W - L - R));
      add(svg, "rect", { x: L, y: by, width: w, height: 18, rx: 3, class: hot ? "hot" : "fill" });
      add(svg, "text", { x: L + w + 8, y: by + 14, class: "value" }, text);
    });
  });
}

// ------------------------------------------------------------------- lab

// ./lab run tree.scm --at 'seed=N check': [events, last event of each turn
// and its thread].
const SEEDS = {
  1: [1216, [942, 0], [991, 1], [1016, 2], [1185, 0], [1215, 2], [1216, 0]],
  2: [1309, [658, 0], [723, 1], [728, 2], [889, 0], [1205, 3], [1211, 1], [1309, 0]],
  3: [1338, [765, 0], [871, 1], [886, 2], [891, 3], [1062, 0], [1146, 1], [1176, 2], [1177, 0], [1207, 1], [1213, 3], [1219, 2], [1254, 1], [1260, 2], [1266, 3], [1338, 0]],
  4: [1191, [745, 0], [781, 1], [1101, 0], [1136, 2], [1142, 1], [1146, 0], [1151, 3], [1191, 0]],
  5: [1189, [1048, 0], [1079, 1], [1124, 2], [1125, 1], [1189, 0]],
  6: [1328, [788, 0], [877, 1], [930, 2], [945, 3], [1028, 0], [1128, 1], [1208, 2], [1221, 0], [1260, 1], [1266, 3], [1328, 0]],
  7: [1401, [690, 0], [745, 1], [770, 2], [775, 3], [805, 0], [971, 3], [1080, 2], [1159, 3], [1202, 2], [1220, 0], [1226, 1], [1244, 3], [1401, 0]],
};
const BAD = [1227, 1238]; // of seed 7

const cells = document.getElementById("cells");
if (cells) {
  const canvas = document.createElement("canvas");
  cells.appendChild(canvas);
  const draw = () => {
    const W = cells.clientWidth, columns = 60, size = W / columns, rows = Math.ceil(1401 / columns);
    const scale = devicePixelRatio || 1, style = getComputedStyle(cells), pen = canvas.getContext("2d");
    canvas.width = W * scale;
    canvas.height = rows * size * scale;
    canvas.style.width = W + "px";
    canvas.style.height = rows * size + "px";
    pen.scale(scale, scale);
    for (let n = 1; n <= 1401; n++) {
      pen.fillStyle = style.getPropertyValue(n >= BAD[0] && n <= BAD[1] ? "--accent" : "--mark");
      pen.fillRect(((n - 1) % columns) * size, Math.floor((n - 1) / columns) * size, size - 1.5, size - 1.5);
    }
  };
  new ResizeObserver(draw).observe(cells);
  matchMedia("(prefers-color-scheme: dark)").addEventListener("change", draw);
}

plot("needle", 7 * 30 + 26, "Seven runs of 1,189 to 1,401 events. Only seed 7 has events where a collection crashes the program: 1,227 to 1,238.", (svg, W) => {
  const L = 60, R = 74, x = (n) => L + (n / 1401) * (W - L - R);
  Object.entries(SEEDS).forEach(([seed, [events]], i) => {
    const y = i * 30 + 6;
    add(svg, "text", { x: 0, y: y + 11, class: "name" }, "seed " + seed);
    add(svg, "rect", { x: L, y, width: x(events) - L, height: 14, rx: 3, class: "pale" });
    if (seed === "7") add(svg, "rect", { x: x(BAD[0]) - 1, y: y - 4, width: Math.max(4, x(BAD[1]) - x(BAD[0]) + 1), height: 22, rx: 2, class: "hot" });
    add(svg, "text", { x: x(events) + 8, y: y + 11, class: "value" }, seed === "7" ? "12 crash" : "none");
  });
  for (const n of [0, 500, 1000]) add(svg, "text", { x: x(n), y: 7 * 30 + 20, class: "axis", "text-anchor": n ? "middle" : "start" }, n ? num(n) : "event 0");
});

const seeds = document.getElementById("seeds");
if (seeds) {
  let seed = "7";
  const tip = document.getElementById("lanes-tip"), box = document.getElementById("lanes");
  const draw = plot("lanes", 4 * 40 + 30, "Which of four threads runs at each event", (svg, W) => {
    const [events, ...turns] = SEEDS[seed];
    const L = 74, from = 600, x = (n) => L + ((n - from) / (1401 - from)) * (W - L - 4);
    for (let t = 0; t < 4; t++) {
      add(svg, "text", { x: 0, y: t * 40 + 24, class: "name" }, "thread " + (t + 1));
      add(svg, "line", { x1: L, x2: x(events), y1: t * 40 + 20, y2: t * 40 + 20, class: "lane" });
    }
    let first = 1;
    turns.forEach(([last, t], i) => {
      const a = x(Math.max(first, from)), b = x(last + 1), y = t * 40 + 8;
      if (i) add(svg, "line", { x1: a, x2: a, y1: turns[i - 1][1] * 40 + 20, y2: y + 12, class: "step" });
      const bar = add(svg, "rect", { x: a, y, width: Math.max(2, b - a - 1), height: 24, rx: 2, class: "fill" });
      hover(bar, box, tip, `thread ${t + 1} runs<br>events ${num(first)} to ${num(last)}`, (a + b) / 2, y);
      first = last + 1;
    });
    if (seed === "7") {
      const a = x(BAD[0]);
      add(svg, "rect", { x: a, y: 2 * 40 + 48, width: Math.max(4, x(BAD[1] + 1) - a), height: 24, class: "hot" });
      add(svg, "text", { x: x(1251), y: 3 * 40 + 24, class: "value" }, W < 900 ? "crash" : "a collection here crashes");
    }
    for (const n of [600, 800, 1000, 1200, 1400]) {
      add(svg, "text", { x: x(n), y: 4 * 40 + 22, class: "axis", "text-anchor": n === 600 ? "start" : n === 1400 ? "end" : "middle" }, num(n));
    }
  });
  const say = () => {
    const [events, ...turns] = SEEDS[seed];
    document.getElementById("lanes-summary").textContent =
      `Seed ${seed}: ${num(events)} events in ${turns.length} turns, every time.`;
  };
  for (const s in SEEDS) {
    const b = document.createElement("button");
    b.textContent = "seed " + s;
    b.setAttribute("aria-pressed", s === seed);
    b.addEventListener("click", () => {
      seed = s;
      for (const o of seeds.children) o.setAttribute("aria-pressed", o === b);
      tip.hidden = true;
      say();
      draw();
    });
    seeds.appendChild(b);
  }
  say();
}

bars("funnel", "2,454,056 events; 1,275 places in the code; 320 runs; 1 failure", [
  ["events in one run", 2454056, "2,454,056"],
  ["places in the code", 1275, "1,275"],
  ["runs tried", 320, "320"],
  ["failures", 1, "1", true],
], (v) => Math.log10(v * 1.3) / Math.log10(2454056 * 1.3));

plot("writes", 230, "The value written to v[2]: 4 at event 139, then 202 at event 331, and 4 more every 8 events up to 298", (svg, W, H) => {
  const box = document.getElementById("writes"), tip = document.getElementById("writes-tip");
  const L = 44, B = 26, x = (n) => L + (n / 540) * (W - L - 10), y = (v) => H - B - (v / 300) * (H - B - 14);
  for (const v of [0, 100, 200, 300]) {
    add(svg, "line", { x1: L, x2: W - 10, y1: y(v), y2: y(v), class: "lane" });
    add(svg, "text", { x: L - 8, y: y(v) + 4, "text-anchor": "end", class: "axis" }, v);
  }
  const writes = [[14, 0], [139, 4]];
  for (let k = 0; k < 25; k++) writes.push([331 + 8 * k, 202 + 4 * k]);
  let d = `M${x(14)} ${y(0)}`;
  for (const [n, v] of writes.slice(1)) d += `H${x(n)}V${y(v)}`;
  add(svg, "path", { d: d + `H${x(540)}`, class: "curve" });
  for (const [n, v] of writes) {
    const good = n < 331;
    add(svg, "circle", { cx: x(n), cy: y(v), r: n === 331 ? 5 : 3, class: good ? "fill" : "hot" });
    const hit = add(svg, "rect", { x: x(n) - (good ? 14 : 4), y: 0, width: good ? 28 : 8, height: H - B, class: "hit" });
    hover(hit, box, tip, `event ${n}: writes <b>${v}</b><br>${n === 14 ? "who.scm:13" : good ? "fill, who.scm:2" : "who.scm:5"}`, x(n), y(v));
  }
  add(svg, "text", { x: x(139), y: y(4) - 12, "text-anchor": "middle", class: "value" }, "fill writes 4");
  add(svg, "text", { x: x(331) - 10, y: y(202) + 4, "text-anchor": "end", class: "value" }, W < 620 ? "who.scm:5" : "who.scm:5 writes 202 over it");
  for (const n of [100, 200, 300, 400, 500]) add(svg, "text", { x: x(n), y: H - 6, "text-anchor": "middle", class: "axis" }, n);
  add(svg, "text", { x: L, y: H - 6, class: "axis" }, "event");
});

bars("builds-plot", "Seconds for a build: 0.1 to 129", [
  ["built before, under any name", 0.137, "0.1 s"],
  ["a release", 2.2, "2.2 s"],
  ["a commit that CI has built", 4.5, "4.5 s"],
  ["a change in the kernel library", 51, "51 s"],
  ["a change in the Rust code", 61, "61 s"],
  ["a change in the compiler", 129, "129 s"],
], (v) => v / 129);

bars("runs-plot", "Saved runs by situation, 2,081 in all", [
  ["alone", 215, "215"],
  ["alone, all code compiled at once", 215, "215"],
  ["alone, seed 1", 215, "215"],
  ["in a thread", 215, "215"],
  ["in a future", 215, "215"],
  ["in an interrupt", 215, "215"],
  ["four copies in par-map", 215, "215"],
  ["four copies, seed 1", 215, "215"],
  ["special schedules, 6 programs", 361, "361"],
], (v) => v / 361);

// -------------------------------------------------------------- debugger

// What tera printed. The marks say what happened at each call: "x" the
// debugger acts, "." it runs as usual, "-" it does not run.
const QUESTIONS = [
  ["What are the values?", "xxxx", "It prints a line each time, and the program goes on.",
    `$ tera --batch --break 'shop.scm:10 log: {item}: {count} x {each}' shop.scm
[shop.scm:10] tea: 2 x 3
[shop.scm:10] cake: 1 x 4
[shop.scm:10] tea: 1 x 3
[shop.scm:10] scone: 2 x #f
... and then the program's own error`],
  ["When does it go wrong?", "...x", "It stops at the first call where the condition is true.",
    `$ tera --batch --break 'shop.scm:10 if: (not each)' shop.scm
called from (outermost first):
  shop.scm:19:10
      (total '((tea . 1) (scone . 2)))
  (library code: fold)
  shop.scm:14:18
      (line-total (car line) (cdr line))

stopped: shop.scm:10 if: (not each)
 --> shop.scm:10:5, in \`line-total\`

 8 | (define (line-total item count)
 9 |   (let ((each (price item)))
10 |     (* count each)))
   |     ^ here

> locals
  item = scone
  count = 2
  each = #f
stopped here: the rest of the program did not run`],
  ["Where is the error raised?", "...x", "It stops where the error starts, even if the program catches it later.",
    `$ tera --batch --catch wrong-type-arg shop.scm
stopped: \`wrong-type-arg' raised
error: \`*\` needs a number as argument 2, but got #f
 --> shop.scm:10:5, in \`line-total\`

10 |     (* count each)))
   |              ^^^^ this is #f

likely cause: a lookup that found nothing. In this file, \`assq-ref\` (line 6) can return #f.
> locals
  item = scone
  count = 2
  each = #f`],
  ["What happens step by step?", "x---", "It walks through the first call, shows what you ask, and ends the program.",
    `$ tera --batch --break 'line-total pre: next ;; next ;; locals ;; finish' shop.scm
... (the calls and the source, as above)
> next
 --> shop.scm:9:16, in \`line-total\`
> next
 --> shop.scm:10:5, in \`line-total\`
> locals
  item = tea
  count = 2
  each = 3
> finish
\`line-total' returned 6
stopped here: the rest of the program did not run`],
  ["What does it return?", ".x..", "It runs one call to its end and shows the value. Then the program goes on.",
    `$ tera --batch --break "line-total if: (eq? item 'cake) do: finish" shop.scm
... (the calls and the source, as above)
> finish
\`line-total' returned 4
... and the program goes on`],
];
const CALLS = ["tea × 2", "cake × 1", "tea × 1", "scone × 2"];

// A button for each name in the element ID; SHOW gets the number of the
// picked one. The first is picked.
function choices(id, names, show) {
  const box = document.getElementById(id);
  if (!box) return;
  const pick = (i) => {
    [...box.children].forEach((b, j) => b.setAttribute("aria-pressed", i === j));
    show(i);
  };
  names.forEach((name, i) => {
    const b = document.createElement("button");
    b.textContent = name;
    b.addEventListener("click", () => pick(i));
    box.appendChild(b);
  });
  pick(0);
}

// Boxes in the element ID: [text, mark]. KINDS has a class and a
// description for each mark.
function boxes(id, rows, kinds) {
  const box = document.getElementById(id);
  box.setAttribute("aria-label", rows.map(([text, mark]) => `${text}: ${kinds[mark][1]}`).join("; "));
  box.replaceChildren(...rows.map(([text, mark]) => {
    const d = document.createElement("div");
    d.className = kinds[mark][0];
    d.textContent = text;
    return d;
  }));
}

choices("questions-pick", QUESTIONS.map(([name]) => name), (i) => {
  const [, marks, title, output] = QUESTIONS[i];
  document.getElementById("question-title").textContent = title;
  boxes("calls", CALLS.map((c, k) => [c, marks[k]]),
    { x: ["on", "the debugger acts"], ".": ["", "runs as usual"], "-": ["off", "does not run"] });
  document.getElementById("question-output").textContent = output;
});

plot("steps-plot", 230, "next goes to line 10 of line-total; step goes into price, line 6; finish goes to where line-total returns", (svg, W) => {
  const L = W < 620 ? 74 : 130, levels = [["total", 30], ["line-total", 110], ["price", 190]];
  const x = (f) => L + f * (W - L - 40);
  for (const [name, y] of levels) {
    add(svg, "text", { x: 0, y: y + 5, class: "name" }, name);
    add(svg, "line", { x1: L, x2: W, y1: y, y2: y, class: "lane" });
  }
  const seg = (a, b, y) => add(svg, "rect", { x: x(a), y: y - 5, width: x(b) - x(a), height: 10, rx: 3, class: "pale" });
  seg(0, 0.12, 30); seg(0.12, 0.3, 110); seg(0.3, 0.5, 190); seg(0.5, 0.82, 110); seg(0.82, 1, 30);
  for (const [f, a, b] of [[0.12, 30, 110], [0.3, 110, 190], [0.5, 190, 110], [0.82, 110, 30]]) {
    add(svg, "line", { x1: x(f), x2: x(f), y1: a, y2: b, class: "step" });
  }
  const dot = (f, y, text, dy, cls) => {
    add(svg, "circle", { cx: x(f), cy: y, r: 7, class: cls });
    add(svg, "text", { x: x(f), y: y + dy, "text-anchor": "middle", class: "value" }, text);
  };
  dot(0.24, 110, "here", -16, "fill");
  dot(0.36, 190, "step", 28, "hot");
  dot(0.58, 110, "next", -16, "hot");
  dot(0.82, 110, "finish", 28, "hot");
});

// bench/apps with `--break nothing-has-this-name`, over the same program
// without the debugger, by wall time.
const COSTS = [
  ["rationals", 1.3],
  ["bignum-factorial", 1.4],
  ["regex", 1.4],
  ["pi-digits", 1.5],
  ["hash-tables", 1.5],
  ["io-read-lines", 2.9],
  ["io-write-lines", 3.3],
  ["callcc-generators", 3.7],
  ["match", 3.8],
  ["hello", 3.9],
  ["json", 4.1],
  ["alists", 5.1],
  ["records", 6.2],
  ["exceptions", 6.6],
  ["string-ports", 6.7],
  ["flonum-kernel", 9.6],
  ["bytevectors", 10.3],
  ["io-read-chars", 12.3],
  ["goops", 12.6],
  ["closures", 15.9],
  ["vectors", 20.0],
  ["fixnum-loop", 39.6],
];
bars("cost-plot", "Times slower with a breakpoint, for each program: 1.3 to 39.6", COSTS.map(([name, times]) => [name, times, times.toFixed(1) + "x"]), (v) => v / 39.6);

// ------------------------------------------------------------------ REPL

// What tera-repl printed, and what the REPL holds after each step: "x"
// changed by it, "." still there, "-" not there.
const REPAIR = [
  ["1. Load", "The program is loaded and stays.",
    [["shop.scm", "x"], ["prices: tea, cake", "x"], ["no error", "-"], ["no result", "-"]],
    `$ tera-repl serve &
$ tera-repl load shop.scm`],
  ["2. Run", "The call fails. It stops there and stays open as e1.",
    [["shop.scm", "."], ["prices: tea, cake", "."], ["error e1", "x"], ["no result", "-"]],
    `$ tera-repl eval "(total '((tea . 1) (scone . 2)))"
called from (outermost first):
  shop.scm:14:18
      (line-total (car line) (cdr line))

error: \`*\` needs a number as argument 2, but got #f
 --> shop.scm:10:5, in \`line-total\`

10 |     (* count each)))
   |              ^^^^ this is #f

likely cause: a lookup that found nothing. In this file, \`assq-ref\` (line 6) can return #f.
note: \`count\` is 2
note: \`each\` is #f

This error is e1: \`tera-repl frames e1' looks into it.`],
  ["3. Look", "The variables of every open call are there, and code can use them.",
    [["shop.scm", "."], ["prices: tea, cake", "."], ["error e1", "."], ["$1 = #f", "x"]],
    `$ tera-repl frames e1
0  line-total  shop.scm:10:5
     item = scone
     count = 2
     each = #f
1  _  shop.scm:14:18
     line = (scone . 2)
     sum = 3
... (library code: fold)
$ tera-repl eval --in e1 '(price item)'
$1 = #f`],
  ["4. Fix", "The cause is missing data, so the fix is a price.",
    [["shop.scm", "."], ["prices: scone, tea, cake", "x"], ["error e1", "."], ["$1 = #f", "."]],
    `$ tera-repl eval "(set! prices (acons 'scone 2 prices))"`],
  ["5. Go on", "The failed call runs again, and the sum goes on from the 3 it had.",
    [["shop.scm", "."], ["prices: scone, tea, cake", "."], ["no error", "-"], ["$2 = 7", "x"]],
    `$ tera-repl retry e1
$2 = 7`],
  ["6. Ask more", "The program and its data are still there for the next question.",
    [["shop.scm", "."], ["prices: scone, tea, cake", "."], ["no error", "-"], ["$3 = 10", "x"]],
    `$ tera-repl eval "(total '((cake . 1) (scone . 3)))"
$3 = 10`],
];
choices("repair-pick", REPAIR.map(([name]) => name), (i) => {
  const [, title, state, output] = REPAIR[i];
  document.getElementById("repair-title").textContent = title;
  boxes("repair-state", state,
    { x: ["on", "changed by this step"], ".": ["", "still there"], "-": ["off", "not there"] });
  document.getElementById("repair-output").textContent = output;
});

bars("answer-plot", "Milliseconds until the answer. Small program: 12 run again, 54 in the REPL. Large program: 577 run again, 51 in the REPL.", [
  ["small program, run again", 12, "12 ms"],
  ["small program, in the REPL", 54, "54 ms", true],
  ["large program, run again", 577, "577 ms"],
  ["large program, in the REPL", 51, "51 ms", true],
], (v) => v / 577);
