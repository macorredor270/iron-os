// Progress page of IRON OS. Data comes from data.js (scripts/build-web.py).
"use strict";

const data = window.IRON_DATA;
const REPO = "https://github.com/macorredor270/iron-os/blob/main/";
const $ = (id) => document.getElementById(id);

const middle = (step) => (step.hours[0] + step.hours[1]) / 2;
const percent = (value) => `${Math.round(value * 100)} %`;
const escapeHtml = (text) =>
  text.replace(/[&<>"']/g, (ch) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[ch]);

function renderRoad() {
  const steps = data.steps;
  const total = steps.reduce((sum, step) => sum + middle(step), 0);
  const current = steps.find((step) => !step.done);
  const goal = steps.findIndex((step) => step.code === "H12");

  // Statistics: hours already done (completed steps) against the estimates.
  const doneHours = (list) => list.filter((s) => s.done).reduce((sum, s) => sum + middle(s), 0);
  const toGoal = steps.slice(0, goal + 1);
  const goalTotal = toGoal.reduce((sum, s) => sum + middle(s), 0);
  const left = toGoal.filter((s) => !s.done);
  $("stat-cc").textContent = percent(doneHours(toGoal) / goalTotal);
  $("stat-left").textContent = `${left.reduce((a, s) => a + s.hours[0], 0)}–${left.reduce((a, s) => a + s.hours[1], 0)}`;
  $("stat-all").textContent = percent(doneHours(steps) / total);
  $("stat-steps").textContent = `${steps.filter((s) => s.done).length} / ${steps.length}`;

  // Bar segments sized by estimated hours.
  const bar = $("bar");
  const ticks = $("ticks");
  const positions = {};
  let start = 0;
  for (const step of steps) {
    const width = (middle(step) / total) * 100;
    const segment = document.createElement("div");
    segment.className = "segment" + (step.done ? " done" : step === current ? " current" : "");
    segment.style.width = `${width}%`;
    segment.title = `${step.name} — ${step.state}`;
    const [partsDone, parts] = step.parts;
    if (!step.done && parts > 0) {
      const fill = document.createElement("div");
      fill.className = "fill";
      fill.style.width = `${(partsDone / parts) * 100}%`;
      segment.append(fill);
    }
    bar.append(segment);
    positions[step.code.split(" ")[0]] = start + width;
    if (width > 3.5) {
      const tick = document.createElement("span");
      tick.className = "tick";
      tick.style.left = `${start + width / 2}%`;
      tick.textContent = step.code;
      ticks.append(tick);
    }
    start += width;
  }
  bar.setAttribute("aria-label", `Progreso: ${$("stat-all").textContent} del plan, ${$("stat-cc").textContent} hacia Claude Code`);

  // Objective flags at the end of the step that completes them.
  const flags = $("flags");
  const nextObjective = data.objectives.find((o) => !o.done);
  let previous = -100;
  let low = false;
  for (const objective of [...data.objectives].sort((a, b) => positions[a.step] - positions[b.step])) {
    const at = Math.min(Math.max(positions[objective.step], 2), 98);
    low = at - previous < 11 ? !low : false;
    previous = at;
    const flag = document.createElement("div");
    flag.className = "flag" + (objective.done ? " done" : "") + (objective === nextObjective ? " next" : "")
      + (objective.title === "Claude Code" ? " star" : "") + (low ? " low" : "")
      + (at > 92 ? " right" : at < 8 ? " left" : "");
    flag.style.left = `${at}%`;
    flag.innerHTML = `<span class="name">${objective.done ? "✓ " : "⚑ "}${escapeHtml(objective.title)}</span>`
      + `<span class="detail">${escapeHtml(objective.step)}</span><span class="pole"></span>`;
    flag.title = objective.detail;
    flags.append(flag);
  }

  // Step cards.
  const list = $("steps");
  for (const step of steps) {
    const item = document.createElement("li");
    item.className = "step" + (step.done ? " done" : step === current ? " current" : "") + (step.highlight ? " goal" : "");
    const [partsDone, parts] = step.parts;
    const progress = parts ? ` · ${partsDone}/${parts} partes` : "";
    item.innerHTML = `<h3>${step.number}. ${escapeHtml(step.name)}</h3><p>${escapeHtml(step.gives)}</p>`
      + `<div class="meta"><span>${escapeHtml(step.hoursText)}${/\d$/.test(step.hoursText) ? " h" : ""}${progress}</span><span class="state">${escapeHtml(step.state)}</span></div>`;
    list.append(item);
  }
}

// Small Markdown renderer: headings, lists, code, tables, quotes, links.
function inline(text) {
  return escapeHtml(text)
    .replace(/`([^`]+)`/g, "<code>$1</code>")
    .replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>")
    .replace(/!\[([^\]]*)\]\(([^)]+)\)/g, (m, alt, src) => `<img alt="${alt}" src="${absolute(src)}">`)
    .replace(/\[([^\]]+)\]\(([^)]+)\)/g, (m, label, href) => `<a href="${absolute(href)}">${label}</a>`);
}

let currentPath = "";
function absolute(href) {
  if (/^(https?:|#|mailto:)/.test(href)) return href;
  const base = currentPath.includes("/") ? currentPath.slice(0, currentPath.lastIndexOf("/") + 1) : "";
  return REPO + base + href;
}

function markdown(source) {
  const lines = source.replace(/\r/g, "").split("\n");
  const out = [];
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    if (line.startsWith("```")) {
      const code = [];
      for (i++; i < lines.length && !lines[i].startsWith("```"); i++) code.push(lines[i]);
      out.push(`<pre><code>${escapeHtml(code.join("\n"))}</code></pre>`);
      i++;
    } else if (/^#{1,6} /.test(line)) {
      const level = line.indexOf(" ");
      out.push(`<h${level}>${inline(line.slice(level + 1))}</h${level}>`);
      i++;
    } else if (line.startsWith("|")) {
      const rows = [];
      for (; i < lines.length && lines[i].startsWith("|"); i++) rows.push(lines[i]);
      const cells = (row) => row.trim().replace(/^\||\|$/g, "").split("|").map((c) => c.trim());
      const body = rows.filter((row) => !/^\|[\s:|-]+\|$/.test(row.trim()));
      out.push("<table>" + body.map((row, index) =>
        "<tr>" + cells(row).map((c) => index === 0 ? `<th>${inline(c)}</th>` : `<td>${inline(c)}</td>`).join("") + "</tr>").join("") + "</table>");
    } else if (/^\s*([-*]|\d+\.) /.test(line)) {
      const items = [];
      const ordered = /^\s*\d+\./.test(line);
      for (; i < lines.length && /^\s*([-*]|\d+\.) /.test(lines[i]); i++) {
        const depth = lines[i].match(/^\s*/)[0].length;
        items.push(`<li style="margin-left:${depth * 0.6}em">${inline(lines[i].replace(/^\s*([-*]|\d+\.) /, ""))}</li>`);
      }
      out.push(ordered ? `<ol>${items.join("")}</ol>` : `<ul>${items.join("")}</ul>`);
    } else if (line.startsWith(">")) {
      const quote = [];
      for (; i < lines.length && lines[i].startsWith(">"); i++) quote.push(lines[i].replace(/^>\s?/, ""));
      out.push(`<blockquote>${inline(quote.join(" "))}</blockquote>`);
    } else if (line.trim() === "" || /^<\/?\w/.test(line.trim())) {
      i++; // blank lines and raw HTML (centred logos in READMEs) are skipped
    } else {
      const paragraph = [];
      for (; i < lines.length && lines[i].trim() !== "" && !/^(#|```|\||>|\s*([-*]|\d+\.) )/.test(lines[i]); i++) paragraph.push(lines[i]);
      out.push(`<p>${inline(paragraph.join(" "))}</p>`);
    }
  }
  return out.join("\n");
}

function renderNotes() {
  const notes = $("notes");
  const known = ["raíz", "docs", "platforms", ".github"];
  data.documents.forEach((doc, index) => {
    const button = document.createElement("button");
    const group = known.includes(doc.group) ? doc.group.replace(".", "") : "other";
    button.className = `note c-${group}`;
    button.type = "button";
    button.style.setProperty("--tilt", `${((index * 37) % 7) - 3}deg`);
    const sections = doc.sections.slice(0, 5).map((s) => `<li>${escapeHtml(s.replace(/[*`]/g, ""))}</li>`).join("");
    button.innerHTML = `<h3>${escapeHtml(doc.title.replace(/[*`]/g, ""))}</h3><span class="path">${escapeHtml(doc.path)}</span>`
      + (sections ? `<ul>${sections}</ul>` : "") + `<span class="words">${doc.words} palabras</span>`;
    button.addEventListener("click", () => openReader(doc));
    notes.append(button);
  });
}

function openReader(doc) {
  currentPath = doc.path;
  $("reader-title").textContent = doc.path;
  $("reader-link").href = REPO + doc.path;
  $("reader-body").innerHTML = markdown(doc.body);
  $("reader").showModal();
  $("reader-body").scrollTop = 0;
}

$("reader-close").addEventListener("click", () => $("reader").close());
$("reader").addEventListener("click", (event) => {
  if (event.target === $("reader")) $("reader").close();
});

renderRoad();
renderNotes();
