#!/usr/bin/env node
/**
 * High-performance zero-dependency Node.js server for IRON OS progress & post-it board.
 *
 * Features:
 *   - Serves `web/` (and `/assets/` for local README screenshots/logos)
 *   - Negotiated compression (zstd / br / gzip) via `node:zlib`
 *   - In-memory response cache with SHA-256 ETags and 304 Not Modified
 *   - Live rebuild (`scripts/build-web.py`) and SSE reload when `.md` or `web/` files change
 *
 * Usage:
 *   node scripts/serve-web.mjs [--port 4173] [--host 127.0.0.1]
 */

import { createHash } from "node:crypto";
import { execFile } from "node:child_process";
import { watch } from "node:fs";
import { readFile, stat } from "node:fs/promises";
import { createServer } from "node:http";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { brotliCompress, constants as zlibConstants, gzip, zstdCompress } from "node:zlib";

const execFileAsync = promisify(execFile);
const brotliAsync = promisify(brotliCompress);
const gzipAsync = promisify(gzip);
const zstdAsync = typeof zstdCompress === "function" ? promisify(zstdCompress) : null;

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(__dirname, "..");
const WEB_DIR = path.join(ROOT, "web");
const ASSETS_DIR = path.join(ROOT, "assets");

const args = process.argv.slice(2);
const readArg = (flag, fallback) => {
  const idx = args.indexOf(flag);
  return idx !== -1 && args[idx + 1] ? args[idx + 1] : fallback;
};

const HOST = readArg("--host", process.env.HOST || "127.0.0.1");
const PORT = Number(readArg("--port", process.env.PORT || 4173));

const MIME_TYPES = new Map([
  [".html", "text/html; charset=utf-8"],
  [".js", "text/javascript; charset=utf-8"],
  [".mjs", "text/javascript; charset=utf-8"],
  [".css", "text/css; charset=utf-8"],
  [".json", "application/json; charset=utf-8"],
  [".webp", "image/webp"],
  [".png", "image/png"],
  [".jpg", "image/jpeg"],
  [".svg", "image/svg+xml"],
  [".ico", "image/x-icon"],
]);

const COMPRESSIBLE = new Set([".html", ".js", ".mjs", ".css", ".json", ".svg"]);
const LIVE_RELOAD_SNIPPET =
  `<script>(()=>{const es=new EventSource("/__live");es.onmessage=()=>location.reload();})();</script>`;

/** @type {Map<string, { raw: Buffer, etag: string, mime: string, compressed: Map<string, Buffer> }>} */
const cache = new Map();
/** @type {Set<import("node:http").ServerResponse>} */
const sseClients = new Set();

function resolveSafePath(urlPathname) {
  let decoded;
  try {
    decoded = decodeURIComponent(urlPathname);
  } catch {
    return null;
  }
  const clean = decoded === "/" ? "/index.html" : decoded;
  const rel = clean.replace(/^\/+/, "");
  const isAsset = rel.startsWith("assets/");
  const baseDir = isAsset ? ROOT : WEB_DIR;
  const fullPath = path.resolve(baseDir, rel);

  if (fullPath !== baseDir && !fullPath.startsWith(baseDir + path.sep)) {
    return null;
  }
  if (isAsset && !fullPath.startsWith(ASSETS_DIR + path.sep)) {
    return null;
  }
  return fullPath;
}

async function compressBuffer(buffer, encoding) {
  if (encoding === "zstd" && zstdAsync) {
    return zstdAsync(buffer);
  }
  if (encoding === "br") {
    return brotliAsync(buffer, {
      params: { [zlibConstants.BROTLI_PARAM_QUALITY]: 5 },
    });
  }
  if (encoding === "gzip") {
    return gzipAsync(buffer, { level: 6 });
  }
  return null;
}

function pickEncoding(acceptEncoding = "", ext = "") {
  if (!COMPRESSIBLE.has(ext)) return null;
  const lower = acceptEncoding.toLowerCase();
  if (zstdAsync && /\bzstd\b/.test(lower)) return "zstd";
  if (/\bbr\b/.test(lower)) return "br";
  if (/\bgzip\b/.test(lower)) return "gzip";
  return null;
}

async function loadEntry(filePath) {
  const cached = cache.get(filePath);
  if (cached) return cached;

  const info = await stat(filePath);
  if (!info.isFile()) return null;

  let raw = await readFile(filePath);
  const ext = path.extname(filePath).toLowerCase();
  if (filePath === path.join(WEB_DIR, "index.html")) {
    const html = raw.toString("utf8").replace("</body>", `${LIVE_RELOAD_SNIPPET}\n</body>`);
    raw = Buffer.from(html, "utf8");
  }

  const etag = `"${createHash("sha256").update(raw).digest("base64url").slice(0, 18)}"`;
  const entry = {
    raw,
    etag,
    mime: MIME_TYPES.get(ext) || "application/octet-stream",
    ext,
    compressed: new Map(),
  };
  cache.set(filePath, entry);
  return entry;
}

function broadcastReload() {
  for (const res of sseClients) {
    res.write("data: reload\n\n");
  }
}

let rebuildTimer = null;
let reloadTimer = null;

function scheduleRebuild() {
  clearTimeout(rebuildTimer);
  rebuildTimer = setTimeout(async () => {
    try {
      await execFileAsync("python3", ["-I", path.join(ROOT, "scripts", "build-web.py")], { cwd: ROOT });
      cache.clear();
      broadcastReload();
    } catch (err) {
      console.error("[serve-web] build-web.py error:", err.message);
    }
  }, 150);
}

function scheduleReload() {
  clearTimeout(reloadTimer);
  reloadTimer = setTimeout(() => {
    cache.clear();
    broadcastReload();
  }, 80);
}

const server = createServer(async (req, res) => {
  const url = new URL(req.url || "/", `http://${req.headers.host || HOST}`);

  if (url.pathname === "/__live") {
    res.writeHead(200, {
      "Content-Type": "text/event-stream; charset=utf-8",
      "Cache-Control": "no-cache, no-transform",
      Connection: "keep-alive",
    });
    res.write("retry: 1000\n\n");
    sseClients.add(res);
    req.on("close", () => sseClients.delete(res));
    return;
  }

  if (url.pathname === "/api/health") {
    const payload = Buffer.from(JSON.stringify({ ok: true, node: process.version }));
    res.writeHead(200, {
      "Content-Type": "application/json; charset=utf-8",
      "Cache-Control": "no-store",
      "Content-Length": payload.length,
    });
    res.end(payload);
    return;
  }

  if (req.method !== "GET" && req.method !== "HEAD") {
    res.writeHead(405, { Allow: "GET, HEAD" }).end();
    return;
  }

  const filePath = resolveSafePath(url.pathname);
  if (!filePath) {
    res.writeHead(403, { "Content-Type": "text/plain; charset=utf-8" }).end("Forbidden");
    return;
  }

  let entry;
  try {
    entry = await loadEntry(filePath);
  } catch {
    entry = null;
  }

  if (!entry) {
    res.writeHead(404, { "Content-Type": "text/plain; charset=utf-8" }).end("Not Found");
    return;
  }

  if (req.headers["if-none-match"] === entry.etag) {
    res.writeHead(304, { ETag: entry.etag, "Cache-Control": "no-cache" }).end();
    return;
  }

  const encoding = pickEncoding(req.headers["accept-encoding"], entry.ext);
  let body = entry.raw;
  const headers = {
    "Content-Type": entry.mime,
    "Cache-Control": "no-cache",
    ETag: entry.etag,
    Vary: "Accept-Encoding",
    "X-Content-Type-Options": "nosniff",
  };

  if (encoding && entry.raw.length >= 512) {
    let zipped = entry.compressed.get(encoding);
    if (!zipped) {
      zipped = await compressBuffer(entry.raw, encoding);
      if (zipped) entry.compressed.set(encoding, zipped);
    }
    if (zipped && zipped.length < entry.raw.length) {
      body = zipped;
      headers["Content-Encoding"] = encoding;
    }
  }

  headers["Content-Length"] = body.length;
  res.writeHead(200, headers);
  if (req.method === "HEAD") res.end();
  else res.end(body);
});

const watchers = [];
try {
  watchers.push(
    watch(WEB_DIR, { recursive: false }, (_event, filename) => {
      if (filename && filename !== "data.js") scheduleReload();
      else if (filename === "data.js") scheduleReload();
    }),
    watch(ROOT, { recursive: true }, (_event, filename) => {
      if (!filename || filename.startsWith("build/") || filename.startsWith(".git/")) return;
      if (filename.endsWith(".md")) scheduleRebuild();
    }),
  );
} catch {
  // File watching is optional; server still works without it.
}

function shutdown() {
  for (const w of watchers) w.close();
  for (const res of sseClients) res.end();
  server.close(() => process.exit(0));
}

process.on("SIGINT", shutdown);
process.on("SIGTERM", shutdown);

server.listen(PORT, HOST, () => {
  console.log(`IRON OS web server (Node ${process.version}) listening on http://${HOST}:${PORT}`);
});
