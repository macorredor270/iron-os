// Progress & Post-it Board of IRON OS. Data comes from data.js (scripts/build-web.py).
"use strict";

const data = window.IRON_DATA;
const REPO_BLOB = "https://github.com/macorredor270/iron-os/blob/main/";
const REPO_RAW = "https://raw.githubusercontent.com/macorredor270/iron-os/main/";
const STORAGE_PINS = "iron_web_pins_v1";
const STORAGE_VIEW = "iron_web_view_v1";

const $ = (id) => document.getElementById(id);

const GROUP_META = {
  raíz: { label: "Raíz", color: "#ffe46b", cls: "raíz" },
  docs: { label: "Docs", color: "#9fe7ff", cls: "docs" },
  platforms: { label: "Plataformas", color: "#c4f5a3", cls: "platforms" },
  ".github": { label: ".github", color: "#ffb3c7", cls: "github" },
  other: { label: "Otros", color: "#e2c9ff", cls: "other" },
};

const middle = (step) => (step.hours[0] + step.hours[1]) / 2;
const percent = (value) => `${Math.round(value * 100)} %`;
const escapeHtml = (text) =>
  String(text).replace(/[&<>"']/g, (ch) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[ch]);
const normalizeSearch = (text) =>
  String(text).toLowerCase().normalize("NFD").replace(/[\u0300-\u036f]/g, "");

function groupKey(doc) {
  return GROUP_META[doc.group] ? doc.group : "other";
}

function groupClass(doc) {
  return GROUP_META[groupKey(doc)].cls;
}

function loadPins() {
  try {
    const parsed = JSON.parse(localStorage.getItem(STORAGE_PINS) || "[]");
    return new Set(Array.isArray(parsed) ? parsed : []);
  } catch {
    return new Set();
  }
}

function savePins(pins) {
  try {
    localStorage.setItem(STORAGE_PINS, JSON.stringify([...pins]));
  } catch {
    // Ignore storage errors (private browsing, quota).
  }
}

const state = {
  stepFilter: "all",
  group: "all",
  lang: "all",
  sort: "featured",
  view: (() => {
    try {
      return localStorage.getItem(STORAGE_VIEW) === "list" ? "list" : "grid";
    } catch {
      return "grid";
    }
  })(),
  query: "",
  pins: loadPins(),
  visibleDocs: [],
  openDocPath: null,
};

// Precompute search index once at startup for instant filtering.
const docsByPath = new Map();
const searchIndex = new Map();
for (const doc of data.documents) {
  docsByPath.set(doc.path, doc);
  searchIndex.set(doc.path, {
    titleNorm: normalizeSearch(doc.title),
    pathNorm: normalizeSearch(doc.path),
    sectionsNorm: normalizeSearch(doc.sections.join(" ")),
    bodyNorm: normalizeSearch(doc.body),
  });
}

function slugify(text) {
  return String(text)
    .toLowerCase()
    .replace(/[`*_~]/g, "")
    .replace(/[^\p{L}\p{N}\s-]/gu, "")
    .trim()
    .replace(/\s+/g, "-");
}

function resolveRepoPath(basePath, href) {
  if (!href || /^(https?:|mailto:|#)/.test(href)) return null;
  const [rawPath, hash] = href.split("#");
  const baseParts = basePath.includes("/") ? basePath.split("/").slice(0, -1) : [];
  for (const part of rawPath.split("/")) {
    if (!part || part === ".") continue;
    if (part === "..") baseParts.pop();
    else baseParts.push(part);
  }
  return { path: baseParts.join("/"), hash: hash || "" };
}

function resolveAssetSrc(basePath, src) {
  if (/^https?:/.test(src)) return src;
  const resolved = resolveRepoPath(basePath, src);
  if (!resolved) return src;
  if (resolved.path === "assets/logo/iron-logo.png") return "iron-logo.webp";
  const isLocalHost = location.protocol.startsWith("http")
    && (location.hostname === "localhost" || location.hostname === "127.0.0.1");
  if (isLocalHost && resolved.path.startsWith("assets/")) return "/" + resolved.path;
  return REPO_RAW + resolved.path;
}

// --- Roadmap ---

function findPlanHeadingForStep(stepCode) {
  const plan = docsByPath.get("docs/PLAN.md");
  if (!plan) return "";
  const token = stepCode.split(" ")[0];
  const lines = plan.body.split("\n");
  for (const line of lines) {
    if (line.startsWith("### ")) {
      const heading = line.slice(4).trim();
      if (heading.startsWith(token + " ") || heading.startsWith(token + "—") || heading.includes(token + ".")) {
        return slugify(heading);
      }
      if (token === "G2" || token === "G3") {
        if (heading.startsWith("G —")) return slugify(heading);
      }
      if (token === "Base") {
        if (heading.startsWith("H0 ")) return slugify(heading);
      }
    }
  }
  return "orden-de-trabajo";
}

function openStepInPlan(stepCode) {
  const plan = docsByPath.get("docs/PLAN.md");
  if (!plan) return;
  openReader(plan, findPlanHeadingForStep(stepCode));
}

function renderRoad() {
  const steps = data.steps;
  const total = steps.reduce((sum, step) => sum + middle(step), 0);
  const current = steps.find((step) => !step.done);
  const goal = steps.findIndex((step) => step.code === "H12");

  const doneHours = (list) => list.filter((s) => s.done).reduce((sum, s) => sum + middle(s), 0);
  const toGoal = steps.slice(0, goal + 1);
  const goalTotal = toGoal.reduce((sum, s) => sum + middle(s), 0);
  const left = toGoal.filter((s) => !s.done);

  $("stat-cc").textContent = percent(doneHours(toGoal) / goalTotal);
  $("stat-left").textContent = `${left.reduce((a, s) => a + s.hours[0], 0)}–${left.reduce((a, s) => a + s.hours[1], 0)}`;
  $("stat-all").textContent = percent(doneHours(steps) / total);
  $("stat-steps").textContent = `${steps.filter((s) => s.done).length} / ${steps.length}`;

  const bar = $("bar");
  const ticks = $("ticks");
  bar.textContent = "";
  ticks.textContent = "";

  const positions = {};
  let start = 0;
  for (const step of steps) {
    const width = (middle(step) / total) * 100;
    const segment = document.createElement("button");
    segment.type = "button";
    segment.className = "segment" + (step.done ? " done" : step === current ? " current" : "");
    segment.style.width = `${width}%`;
    segment.title = `${step.name} — ${step.state} (pulsa para abrir en PLAN.md)`;
    segment.setAttribute("aria-label", `${step.name}: ${step.state}`);
    segment.addEventListener("click", () => openStepInPlan(step.code));

    const [partsDone, partsPartial, parts] = step.parts;
    if (!step.done && parts > 0) {
      const fill = document.createElement("div");
      fill.className = "fill";
      fill.style.width = `${((partsDone + partsPartial * 0.5) / parts) * 100}%`;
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

  const flags = $("flags");
  flags.textContent = "";
  const nextObjective = data.objectives.find((o) => !o.done);
  // Three label lanes: a flag takes the first lane whose last label ends
  // before its own label starts (labels are 112 px wide, centred on `at`).
  const barWidth = bar.getBoundingClientRect().width || 1000;
  const minGap = (112 / barWidth) * 100 + 0.5;
  const laneLast = [-Infinity, -Infinity, -Infinity];
  for (const objective of [...data.objectives].sort((a, b) => positions[a.step] - positions[b.step])) {
    const at = Math.min(Math.max(positions[objective.step], 2), 98);
    let lane = laneLast.findIndex((last) => at - last >= minGap);
    if (lane === -1) lane = laneLast.indexOf(Math.min(...laneLast));
    laneLast[lane] = at;
    const flag = document.createElement("button");
    flag.type = "button";
    flag.className = "flag" + (objective.done ? " done" : "") + (objective === nextObjective ? " next" : "")
      + (objective.title === "Claude Code" ? " star" : "") + (lane === 1 ? " low" : lane === 2 ? " high" : "")
      + (at > 92 ? " right" : at < 8 ? " left" : "");
    flag.style.left = `${at}%`;
    flag.innerHTML = `<span class="name">${objective.done ? "✓ " : "⚑ "}${escapeHtml(objective.title)}</span>`
      + `<span class="detail">${escapeHtml(objective.step)}</span><span class="pole"></span>`;
    flag.title = `${objective.title}: ${objective.detail}`;
    flag.addEventListener("click", () => openStepInPlan(objective.step));
    flags.append(flag);
  }

  renderStepsList();
}

function renderStepsList() {
  const steps = data.steps;
  const current = steps.find((step) => !step.done);
  const filtered = steps.filter((step) => {
    if (state.stepFilter === "done") return step.done;
    if (state.stepFilter === "todo") return !step.done;
    return true;
  });

  const list = $("steps");
  const frag = document.createDocumentFragment();
  for (const step of filtered) {
    const item = document.createElement("li");
    item.className = "step" + (step.done ? " done" : step === current ? " current" : "") + (step.highlight ? " goal" : "");
    item.tabIndex = 0;
    const [partsDone, partsPartial, parts] = step.parts;
    const progress = parts
      ? ` · ${partsDone}/${parts} completas` + (partsPartial ? ` + ${partsPartial} parciales` : "")
      : "";
    const hoursSuffix = /\d$/.test(step.hoursText) ? " h" : "";
    item.innerHTML = `<h3>${step.number}. ${escapeHtml(step.name)}</h3>`
      + `<p>${escapeHtml(step.gives)}</p>`
      + `<div class="meta"><span>${escapeHtml(step.hoursText)}${hoursSuffix}${progress}</span>`
      + `<span class="state">${escapeHtml(step.state)}</span></div>`;
    item.addEventListener("click", () => openStepInPlan(step.code));
    item.addEventListener("keydown", (e) => {
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        openStepInPlan(step.code);
      }
    });
    frag.append(item);
  }
  list.replaceChildren(frag);
}

// --- Post-it Board ---

function getSearchSnippet(doc, queryNorm) {
  if (!queryNorm) return escapeHtml(doc.excerpt || "");
  const lines = doc.body.split("\n");
  for (const raw of lines) {
    const line = raw.trim();
    if (!line || line.startsWith("```") || line.startsWith("<")) continue;
    const clean = line.replace(/^#+\s*/, "").replace(/[*`]/g, "");
    const idx = normalizeSearch(clean).indexOf(queryNorm);
    if (idx !== -1) {
      const start = Math.max(0, idx - 36);
      const end = Math.min(clean.length, idx + queryNorm.length + 74);
      const prefix = start > 0 ? "…" : "";
      const suffix = end < clean.length ? "…" : "";
      const slice = clean.slice(start, end);
      const relIdx = idx - start;
      return prefix
        + escapeHtml(slice.slice(0, relIdx))
        + "<mark>" + escapeHtml(slice.slice(relIdx, relIdx + queryNorm.length)) + "</mark>"
        + escapeHtml(slice.slice(relIdx + queryNorm.length))
        + suffix;
    }
  }
  return escapeHtml(doc.excerpt || "");
}

function filterAndSortDocs() {
  const q = normalizeSearch(state.query.trim());
  const list = data.documents.filter((doc) => {
    if (state.group === "pinned") {
      if (!state.pins.has(doc.path)) return false;
    } else if (state.group !== "all" && groupKey(doc) !== state.group) {
      return false;
    }

    if (state.lang !== "all") {
      if (state.lang === "es" && !doc.lang.includes("es")) return false;
      if (state.lang === "en" && !doc.lang.includes("en")) return false;
    }

    if (q) {
      const idx = searchIndex.get(doc.path);
      return idx.titleNorm.includes(q)
        || idx.pathNorm.includes(q)
        || idx.sectionsNorm.includes(q)
        || idx.bodyNorm.includes(q);
    }
    return true;
  });

  list.sort((a, b) => {
    const aPin = state.pins.has(a.path) ? 1 : 0;
    const bPin = state.pins.has(b.path) ? 1 : 0;
    if (aPin !== bPin) return bPin - aPin;

    if (state.sort === "featured") {
      const aFeat = a.featured ? 1 : 0;
      const bFeat = b.featured ? 1 : 0;
      if (aFeat !== bFeat) return bFeat - aFeat;
      return a.path.localeCompare(b.path);
    }
    if (state.sort === "words") return b.words - a.words;
    if (state.sort === "title") return a.title.localeCompare(b.title, "es");
    return (a.path.split("/").length - b.path.split("/").length) || a.path.localeCompare(b.path);
  });

  return list;
}

function renderGroupFilters() {
  const counts = new Map([["all", data.documents.length]]);
  for (const key of Object.keys(GROUP_META)) counts.set(key, 0);
  for (const doc of data.documents) {
    const k = groupKey(doc);
    counts.set(k, (counts.get(k) || 0) + 1);
  }

  const container = $("group-filters");
  const frag = document.createDocumentFragment();

  const addChip = (key, label, color, count) => {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "pill" + (state.group === key ? " active" : "");
    btn.dataset.group = key;
    btn.innerHTML = (color ? `<span class="swatch" style="background:${color}"></span>` : "")
      + `<span>${escapeHtml(label)}</span>`
      + `<span class="pill-count">${count}</span>`;
    btn.addEventListener("click", () => {
      state.group = key;
      renderGroupFilters();
      renderNotes();
    });
    frag.append(btn);
  };

  addChip("all", "Todos", null, counts.get("all"));
  for (const [key, meta] of Object.entries(GROUP_META)) {
    const c = counts.get(key) || 0;
    if (c > 0) addChip(key, meta.label, meta.color, c);
  }
  if (state.pins.size > 0) {
    addChip("pinned", "★ Fijados", "#ffd400", state.pins.size);
  } else if (state.group === "pinned") {
    state.group = "all";
  }

  container.replaceChildren(frag);
}

function renderNotes() {
  const docs = filterAndSortDocs();
  state.visibleDocs = docs;
  const q = normalizeSearch(state.query.trim());

  const notesEl = $("notes");
  notesEl.className = "notes" + (state.view === "list" ? " view-list" : "");
  $("notes-count").textContent = `${docs.length} de ${data.documents.length}`;
  $("notes-empty").hidden = docs.length > 0;

  const frag = document.createDocumentFragment();
  docs.forEach((doc, index) => {
    const pinned = state.pins.has(doc.path);
    const card = document.createElement("article");
    card.className = `note c-${groupClass(doc)}${pinned ? " is-pinned" : ""}`;
    const tilt = (((index * 37) % 7) - 3) * 0.65;
    const tapeTilt = (((index * 19) % 5) - 2) * 1.4;
    card.style.setProperty("--tilt", `${tilt.toFixed(2)}deg`);
    card.style.setProperty("--tape-tilt", `${tapeTilt.toFixed(1)}deg`);

    const top = document.createElement("div");
    top.className = "note-top";

    const badges = document.createElement("div");
    badges.className = "note-badges";
    badges.innerHTML = `<span class="note-lang">${escapeHtml(doc.lang)}</span>`
      + (doc.featured ? `<span class="note-star-tag">Esencial</span>` : "");

    const pinBtn = document.createElement("button");
    pinBtn.type = "button";
    pinBtn.className = "note-pin";
    pinBtn.setAttribute("aria-pressed", String(pinned));
    pinBtn.title = pinned ? "Quitar de fijados" : "Fijar posit";
    pinBtn.setAttribute("aria-label", pinned ? `Quitar ${doc.title} de fijados` : `Fijar ${doc.title}`);
    pinBtn.textContent = pinned ? "★" : "☆";
    pinBtn.addEventListener("click", () => {
      if (state.pins.has(doc.path)) state.pins.delete(doc.path);
      else state.pins.add(doc.path);
      savePins(state.pins);
      renderGroupFilters();
      renderNotes();
    });

    top.append(badges, pinBtn);

    const openBtn = document.createElement("button");
    openBtn.type = "button";
    openBtn.className = "note-open";
    const snippetHtml = getSearchSnippet(doc, q);
    const sectionsHtml = doc.sections.slice(0, 4).map((s) => `<li>${escapeHtml(s)}</li>`).join("");
    const metaLabel = GROUP_META[groupKey(doc)].label;

    openBtn.innerHTML = `<h3>${escapeHtml(doc.title)}</h3>`
      + `<span class="path">${escapeHtml(doc.path)}</span>`
      + (snippetHtml ? `<p class="excerpt">${snippetHtml}</p>` : "")
      + (sectionsHtml ? `<ul>${sectionsHtml}</ul>` : "")
      + `<div class="note-foot"><span>${doc.words} palabras · ~${doc.readMin} min</span><span>${escapeHtml(metaLabel)}</span></div>`;

    openBtn.addEventListener("click", () => openReader(doc));
    card.append(top, openBtn);
    frag.append(card);
  });

  notesEl.replaceChildren(frag);
}

// --- Markdown Renderer ---

function parseReferenceLinks(lines) {
  const refs = new Map();
  const kept = [];
  let inCode = false;
  for (const line of lines) {
    if (line.startsWith("```")) inCode = !inCode;
    if (!inCode) {
      const m = line.match(/^\[([^\]]+)\]:\s*(\S+)(?:\s+["'(].*["')])?\s*$/);
      if (m) {
        refs.set(m[1].toLowerCase(), m[2]);
        continue;
      }
    }
    kept.push(line);
  }
  return { refs, lines: kept };
}

function sanitizeCenteredHtml(block, basePath) {
  // Parse centered HTML intro blocks from README.md / README.es.md safely.
  const template = document.createElement("template");
  template.innerHTML = block;
  const walk = (node) => {
    if (node.nodeType === Node.TEXT_NODE) return escapeHtml(node.textContent);
    if (node.nodeType === Node.DOCUMENT_FRAGMENT_NODE) {
      return [...node.childNodes].map(walk).join("");
    }
    if (node.nodeType !== Node.ELEMENT_NODE) return "";
    const tag = node.tagName.toLowerCase();
    const inner = [...node.childNodes].map(walk).join("");
    if (tag === "br") return "<br>";
    if (tag === "b" || tag === "strong") return `<strong>${inner}</strong>`;
    if (tag === "i" || tag === "em") return `<em>${inner}</em>`;
    if (tag === "img") {
      const src = resolveAssetSrc(basePath, node.getAttribute("src") || "");
      const alt = escapeHtml(node.getAttribute("alt") || "");
      const w = Number(node.getAttribute("width"));
      const style = Number.isFinite(w) && w > 0 ? ` style="max-width:min(${w}px,100%)"` : "";
      return `<img src="${escapeHtml(src)}" alt="${alt}" loading="lazy"${style}>`;
    }
    if (tag === "a") {
      const rawHref = node.getAttribute("href") || "#";
      const resolved = resolveRepoPath(basePath, rawHref);
      if (resolved && docsByPath.has(resolved.path)) {
        return `<a href="#doc=${encodeURIComponent(resolved.path)}" class="md-link-internal" data-doc="${escapeHtml(resolved.path)}" data-anchor="${escapeHtml(resolved.hash)}">${inner}</a>`;
      }
      const abs = resolved ? REPO_BLOB + resolved.path + (resolved.hash ? "#" + resolved.hash : "") : rawHref;
      return `<a href="${escapeHtml(abs)}" target="_blank" rel="noopener">${inner}</a>`;
    }
    if (tag === "p" || tag === "div") return `<div class="md-center">${inner}</div>`;
    return inner;
  };
  return walk(template.content);
}

function renderInline(text, basePath, refs) {
  const tokens = [];
  const stash = (html) => {
    const idx = tokens.length;
    tokens.push(html);
    return `\u0000TOK${idx}\u0000`;
  };

  // 1. Protect inline code first so *, _, [ ] inside code stay literal.
  let work = text.replace(/`([^`]+)`/g, (_, code) => stash(`<code>${escapeHtml(code)}</code>`));
  work = escapeHtml(work);

  const emphasize = (str) => str
    .replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>")
    .replace(/~~([^~]+)~~/g, "<del>$1</del>")
    .replace(/(^|[^\w*])\*(\S(?:[^*]*?\S)?)\*(?!\*)/g, "$1<em>$2</em>")
    .replace(/(^|[^\w])_(\S(?:[^_]*?\S)?)_(?=[^\w]|$)/g, "$1<em>$2</em>");

  // 2. Stash images and links so emphasis never touches href/src attributes.
  work = work.replace(/!\[([^\]]*)\]\(([^)\s]+)(?:\s+"[^"]*")?\)/g, (_, alt, src) => {
    return stash(`<img alt="${alt}" src="${escapeHtml(resolveAssetSrc(basePath, src))}" loading="lazy">`);
  });

  work = work.replace(/\[([^\]]+)\]\(([^)\s]+)(?:\s+"[^"]*")?\)/g, (_, label, href) => {
    return stash(formatLink(emphasize(label), href, basePath));
  });

  work = work.replace(/\[([^\]]+)\]\[([^\]]*)\]/g, (full, label, id) => {
    const href = refs.get((id || label).toLowerCase());
    return href ? stash(formatLink(emphasize(label), href, basePath)) : full;
  });

  work = work.replace(/\[([^\]]+)\](?!\()/g, (full, id) => {
    const href = refs.get(id.toLowerCase());
    return href ? stash(formatLink(id, href, basePath)) : full;
  });

  // 3. Apply emphasis to remaining prose, then restore stashed tokens (twice for nested code-in-link).
  work = emphasize(work);
  work = work.replace(/\u0000TOK(\d+)\u0000/g, (_, i) => tokens[Number(i)]);
  return work.replace(/\u0000TOK(\d+)\u0000/g, (_, i) => tokens[Number(i)]);
}

function formatLink(label, rawHref, basePath) {
  if (rawHref.startsWith("#")) {
    return `<a href="${escapeHtml(rawHref)}" data-anchor="${escapeHtml(rawHref.slice(1))}">${label}</a>`;
  }
  if (/^(https?:|mailto:)/.test(rawHref)) {
    return `<a href="${escapeHtml(rawHref)}" target="_blank" rel="noopener">${label}</a>`;
  }
  const resolved = resolveRepoPath(basePath, rawHref);
  if (resolved && docsByPath.has(resolved.path)) {
    return `<a href="#doc=${encodeURIComponent(resolved.path)}" class="md-link-internal" data-doc="${escapeHtml(resolved.path)}" data-anchor="${escapeHtml(resolved.hash)}">${label}</a>`;
  }
  const target = resolved ? REPO_BLOB + resolved.path + (resolved.hash ? "#" + resolved.hash : "") : rawHref;
  return `<a href="${escapeHtml(target)}" target="_blank" rel="noopener">${label}</a>`;
}

function renderMarkdown(source, basePath) {
  const { refs, lines } = parseReferenceLinks(source.replace(/\r/g, "").split("\n"));
  const out = [];
  const headings = [];
  const usedSlugs = new Map();

  let i = 0;
  while (i < lines.length) {
    const line = lines[i];

    // Fenced code blocks
    if (line.startsWith("```")) {
      const lang = line.slice(3).trim();
      const code = [];
      for (i++; i < lines.length && !lines[i].startsWith("```"); i++) code.push(lines[i]);
      i++;
      const label = escapeHtml(lang || "texto");
      out.push(
        `<div class="code-wrap"><div class="code-bar"><span>${label}</span>`
        + `<button type="button" class="code-copy">Copiar</button></div>`
        + `<pre><code>${escapeHtml(code.join("\n"))}</code></pre></div>`
      );
      continue;
    }

    // Centered HTML block (used in READMEs)
    if (/^<p\s+align="center">/i.test(line.trim())) {
      const block = [];
      for (; i < lines.length; i++) {
        block.push(lines[i]);
        if (/<\/p>/i.test(lines[i])) {
          i++;
          break;
        }
      }
      out.push(sanitizeCenteredHtml(block.join("\n"), basePath));
      continue;
    }

    // Horizontal rule
    if (/^\s*([-*_])\1{2,}\s*$/.test(line)) {
      out.push("<hr>");
      i++;
      continue;
    }

    // Headings
    const hMatch = line.match(/^(#{1,6})\s+(.+)$/);
    if (hMatch) {
      const level = hMatch[1].length;
      const rawHeading = hMatch[2].trim();
      let slug = slugify(rawHeading) || `sec-${headings.length + 1}`;
      const count = usedSlugs.get(slug) || 0;
      usedSlugs.set(slug, count + 1);
      if (count > 0) slug = `${slug}-${count}`;
      if (level >= 2 && level <= 3) {
        headings.push({ level, text: rawHeading.replace(/[*`[\]]/g, ""), id: slug });
      }
      out.push(`<h${level} id="${escapeHtml(slug)}">${renderInline(rawHeading, basePath, refs)}</h${level}>`);
      i++;
      continue;
    }

    // Tables
    if (line.startsWith("|")) {
      const rows = [];
      for (; i < lines.length && lines[i].startsWith("|"); i++) rows.push(lines[i]);
      const splitCells = (row) => row.trim().replace(/^\||\|$/g, "").split("|").map((c) => c.trim());
      const sepIndex = rows.findIndex((r) => /^\|[\s:|-]+\|$/.test(r.trim()));
      const aligns = sepIndex !== -1
        ? splitCells(rows[sepIndex]).map((c) => (c.startsWith(":") && c.endsWith(":") ? "center" : c.endsWith(":") ? "right" : "left"))
        : [];
      const bodyRows = rows.filter((_, idx) => idx !== sepIndex);
      if (bodyRows.length > 0) {
        const head = splitCells(bodyRows[0])
          .map((c, col) => `<th style="text-align:${aligns[col] || "left"}">${renderInline(c, basePath, refs)}</th>`)
          .join("");
        const rest = bodyRows.slice(1).map((row) =>
          "<tr>" + splitCells(row)
            .map((c, col) => `<td style="text-align:${aligns[col] || "left"}">${renderInline(c, basePath, refs)}</td>`)
            .join("") + "</tr>"
        ).join("");
        out.push(`<table><thead><tr>${head}</tr></thead><tbody>${rest}</tbody></table>`);
      }
      continue;
    }

    // Lists (nested UL / OL + task checkboxes)
    if (/^\s*([-*]|\d+\.)\s+/.test(line)) {
      const listLines = [];
      for (; i < lines.length && /^\s*([-*]|\d+\.)\s+/.test(lines[i]); i++) {
        listLines.push(lines[i]);
      }
      out.push(renderListBlock(listLines, basePath, refs));
      continue;
    }

    // Blockquotes
    if (line.startsWith(">")) {
      const quote = [];
      for (; i < lines.length && lines[i].startsWith(">"); i++) {
        quote.push(lines[i].replace(/^>\s?/, ""));
      }
      out.push(`<blockquote><p>${renderInline(quote.join(" "), basePath, refs)}</p></blockquote>`);
      continue;
    }

    // Blank or raw HTML line
    if (line.trim() === "" || /^<\/?\w/.test(line.trim())) {
      i++;
      continue;
    }

    // Paragraph
    const para = [];
    for (; i < lines.length && lines[i].trim() !== "" && !/^(#{1,6}\s|```|\||>|\s*([-*_])\1{2,}\s*$|\s*([-*]|\d+\.)\s)/.test(lines[i]); i++) {
      para.push(lines[i]);
    }
    out.push(`<p>${renderInline(para.join(" "), basePath, refs)}</p>`);
  }

  return { html: out.join("\n"), headings };
}

function renderListBlock(listLines, basePath, refs) {
  let idx = 0;
  function build(minIndent) {
    const first = listLines[idx];
    const ordered = /^\s*\d+\./.test(first);
    const tag = ordered ? "ol" : "ul";
    const startMatch = ordered ? first.match(/^\s*(\d+)\./) : null;
    const startAttr = startMatch && Number(startMatch[1]) !== 1 ? ` start="${startMatch[1]}"` : "";
    const items = [];

    while (idx < listLines.length) {
      const raw = listLines[idx];
      const indent = raw.match(/^\s*/)[0].length;
      if (indent < minIndent) break;
      const isOrdered = /^\s*\d+\./.test(raw);
      if (indent === minIndent && isOrdered !== ordered) break;

      let content = raw.replace(/^\s*(?:[-*]|\d+\.)\s+/, "");
      let taskPrefix = "";
      let taskClass = "";
      const task = content.match(/^\[([ xX])\]\s+(.*)$/);
      if (task) {
        const checked = task[1].toLowerCase() === "x";
        taskClass = ' class="task-item"';
        taskPrefix = `<span class="task-box${checked ? " checked" : ""}" aria-hidden="true">${checked ? "✓" : ""}</span>`;
        content = task[2];
      }
      idx++;

      let nested = "";
      if (idx < listLines.length) {
        const nextIndent = listLines[idx].match(/^\s*/)[0].length;
        if (nextIndent > indent) nested = build(nextIndent);
      }
      items.push(`<li${taskClass}>${taskPrefix}${renderInline(content, basePath, refs)}${nested}</li>`);
    }

    return `<${tag}${startAttr}>${items.join("")}</${tag}>`;
  }

  const baseIndent = listLines[0].match(/^\s*/)[0].length;
  return build(baseIndent);
}

// --- Reader Modal & Deep Linking ---

function scrollReaderTo(anchor) {
  if (!anchor) return;
  const body = $("reader-body");
  const target = body.querySelector(`[id="${CSS.escape(anchor)}"]`)
    || [...body.querySelectorAll("h1,h2,h3,h4")].find((el) => el.id.startsWith(anchor));
  if (target) target.scrollIntoView({ behavior: "smooth", block: "start" });
}

function updatePrevNextButtons() {
  const list = state.visibleDocs.length ? state.visibleDocs : data.documents;
  const idx = list.findIndex((d) => d.path === state.openDocPath);
  $("reader-prev").disabled = idx <= 0;
  $("reader-next").disabled = idx === -1 || idx >= list.length - 1;
}

function openReader(doc, anchor = "", pushHash = true) {
  state.openDocPath = doc.path;
  $("reader-swatch").className = `reader-swatch c-${groupClass(doc)}`;
  $("reader-title").textContent = doc.title;
  $("reader-path").textContent = doc.path;
  $("reader-meta").textContent = `${doc.words} palabras · ~${doc.readMin} min · ${doc.lang.toUpperCase()}`;
  $("reader-link").href = REPO_BLOB + doc.path;

  const { html, headings } = renderMarkdown(doc.body, doc.path);
  const body = $("reader-body");
  body.innerHTML = html;

  const toc = $("reader-toc");
  if (headings.length >= 3) {
    toc.hidden = false;
    toc.innerHTML = `<p class="reader-toc-title">Contenido</p><ul>`
      + headings.map((h) => `<li><a href="#${escapeHtml(h.id)}" class="toc-h${h.level}" data-anchor="${escapeHtml(h.id)}">${escapeHtml(h.text)}</a></li>`).join("")
      + `</ul>`;
  } else {
    toc.hidden = true;
    toc.textContent = "";
  }

  updatePrevNextButtons();
  const dialog = $("reader");
  if (!dialog.open) dialog.showModal();
  body.scrollTop = 0;

  if (pushHash) {
    const newHash = `#doc=${encodeURIComponent(doc.path)}${anchor ? `&s=${encodeURIComponent(anchor)}` : ""}`;
    if (location.hash !== newHash) history.replaceState(null, "", newHash);
  }

  if (anchor) requestAnimationFrame(() => scrollReaderTo(anchor));
}

function navigateReader(delta) {
  const list = state.visibleDocs.length ? state.visibleDocs : data.documents;
  const idx = list.findIndex((d) => d.path === state.openDocPath);
  const next = list[idx + delta];
  if (next) openReader(next);
}

function closeReader() {
  const dialog = $("reader");
  if (dialog.open) dialog.close();
  state.openDocPath = null;
  if (location.hash.startsWith("#doc=")) {
    history.replaceState(null, "", location.pathname + location.search);
  }
}

function handleHashOpen() {
  if (!location.hash.startsWith("#doc=")) return;
  const params = new URLSearchParams(location.hash.slice(1));
  const docPath = params.get("doc");
  const anchor = params.get("s") || "";
  const doc = docPath && docsByPath.get(docPath);
  if (doc) openReader(doc, anchor, false);
}

// --- Event Wiring ---

function wireEvents() {
  // Step filters
  $("step-filters").addEventListener("click", (e) => {
    const btn = e.target.closest("button[data-step-filter]");
    if (!btn) return;
    state.stepFilter = btn.dataset.stepFilter;
    for (const b of $("step-filters").querySelectorAll("button")) {
      b.classList.toggle("active", b === btn);
    }
    renderStepsList();
  });

  // Search
  const searchInput = $("search");
  const clearBtn = $("search-clear");
  const kbdHint = $("search-kbd");
  const syncSearchControls = () => {
    const hasVal = searchInput.value.length > 0;
    clearBtn.hidden = !hasVal;
    kbdHint.hidden = hasVal;
  };
  searchInput.addEventListener("input", () => {
    state.query = searchInput.value;
    syncSearchControls();
    renderNotes();
  });
  clearBtn.addEventListener("click", () => {
    searchInput.value = "";
    state.query = "";
    syncSearchControls();
    renderNotes();
    searchInput.focus();
  });

  // Language filter
  $("lang-filters").addEventListener("click", (e) => {
    const btn = e.target.closest("button[data-lang]");
    if (!btn) return;
    state.lang = btn.dataset.lang;
    for (const b of $("lang-filters").querySelectorAll("button")) {
      b.classList.toggle("active", b === btn);
    }
    renderNotes();
  });

  // Sort
  $("sort").addEventListener("change", (e) => {
    state.sort = e.target.value;
    renderNotes();
  });

  // View toggle
  const viewButtons = document.querySelectorAll(".view-toggle button[data-view]");
  for (const btn of viewButtons) {
    btn.classList.toggle("active", btn.dataset.view === state.view);
    btn.addEventListener("click", () => {
      state.view = btn.dataset.view;
      for (const b of viewButtons) b.classList.toggle("active", b === btn);
      try { localStorage.setItem(STORAGE_VIEW, state.view); } catch {}
      renderNotes();
    });
  }

  // Reset filters
  $("reset-filters").addEventListener("click", () => {
    state.group = "all";
    state.lang = "all";
    state.query = "";
    searchInput.value = "";
    syncSearchControls();
    for (const b of $("lang-filters").querySelectorAll("button")) {
      b.classList.toggle("active", b.dataset.lang === "all");
    }
    renderGroupFilters();
    renderNotes();
  });

  // Header/Footer quick doc links
  document.addEventListener("click", (e) => {
    const link = e.target.closest("a[data-open-doc]");
    if (!link) return;
    const doc = docsByPath.get(link.dataset.openDoc);
    if (doc) {
      e.preventDefault();
      openReader(doc);
    }
  });

  // Reader navigation, TOC, internal links, and code copy
  $("reader-prev").addEventListener("click", () => navigateReader(-1));
  $("reader-next").addEventListener("click", () => navigateReader(1));
  $("reader-close").addEventListener("click", closeReader);
  $("reader").addEventListener("cancel", (e) => {
    e.preventDefault();
    closeReader();
  });
  $("reader").addEventListener("click", (e) => {
    if (e.target === $("reader")) {
      closeReader();
      return;
    }
    const copyBtn = e.target.closest(".code-copy");
    if (copyBtn) {
      const code = copyBtn.closest(".code-wrap")?.querySelector("code")?.textContent || "";
      navigator.clipboard?.writeText(code).then(() => {
        copyBtn.textContent = "¡Copiado!";
        setTimeout(() => { copyBtn.textContent = "Copiar"; }, 1400);
      });
      return;
    }
    const link = e.target.closest("a");
    if (!link) return;
    if (link.dataset.doc) {
      e.preventDefault();
      const target = docsByPath.get(link.dataset.doc);
      if (target) openReader(target, link.dataset.anchor || "");
      return;
    }
    if (link.dataset.anchor) {
      e.preventDefault();
      scrollReaderTo(link.dataset.anchor);
    }
  });

  $("reader-copy").addEventListener("click", () => {
    const btn = $("reader-copy");
    navigator.clipboard?.writeText(location.href).then(() => {
      btn.textContent = "✓";
      setTimeout(() => { btn.textContent = "🔗"; }, 1400);
    });
  });

  // Keyboard shortcuts
  document.addEventListener("keydown", (e) => {
    if ($("reader").open) {
      if (e.key === "ArrowLeft" && !e.metaKey && !e.altKey) navigateReader(-1);
      if (e.key === "ArrowRight" && !e.metaKey && !e.altKey) navigateReader(1);
      return;
    }
    if (e.key === "/" && document.activeElement !== searchInput && !e.ctrlKey && !e.metaKey) {
      e.preventDefault();
      searchInput.focus();
    } else if (e.key === "Escape" && document.activeElement === searchInput && searchInput.value) {
      searchInput.value = "";
      state.query = "";
      syncSearchControls();
      renderNotes();
    }
  });

  window.addEventListener("hashchange", handleHashOpen);
}

renderRoad();
renderGroupFilters();
renderNotes();
wireEvents();
handleHashOpen();
