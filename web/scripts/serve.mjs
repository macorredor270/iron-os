#!/usr/bin/env node
// Serves the built site (web/out) on http://127.0.0.1:4173 with node:http.
//   npm run build && npm run preview [-- --port 8080]
import { createServer } from "node:http";
import { readFile, stat } from "node:fs/promises";
import path from "node:path";

const OUT = path.resolve(import.meta.dirname, "../out");
const port = Number(process.argv[process.argv.indexOf("--port") + 1]) || 4173;
const TYPES = { ".html": "text/html; charset=utf-8", ".js": "text/javascript", ".css": "text/css", ".json": "application/json",
  ".webp": "image/webp", ".png": "image/png", ".svg": "image/svg+xml", ".woff2": "font/woff2", ".woff": "font/woff",
  ".txt": "text/plain; charset=utf-8", ".ico": "image/x-icon", ".webmanifest": "application/manifest+json", ".wasm": "application/wasm", ".pf_meta": "application/octet-stream" };

async function resolve(url) {
  let file = path.join(OUT, decodeURIComponent(new URL(url, "http://x").pathname));
  // `path.join` normalises `..`, so compare against the directory itself or
  // one of its children (`out-evil/` must not pass a plain prefix test).
  if (file !== OUT && !file.startsWith(OUT + path.sep)) return null;
  try { if ((await stat(file)).isDirectory()) file = path.join(file, "index.html"); } catch { return null; }
  return file;
}

createServer(async (req, res) => {
  try {
    const file = await resolve(req.url);
    const body = await readFile(file);
    res.writeHead(200, { "content-type": TYPES[path.extname(file)] || "application/octet-stream" });
    res.end(body);
  } catch {
    // Missing files, malformed escapes (decodeURIComponent throws URIError) and
    // paths outside out/ all end up as the 404 page.
    res.writeHead(404, { "content-type": "text/html; charset=utf-8" });
    res.end(await readFile(path.join(OUT, "404.html")).catch(() => "404"));
  }
}).listen(port, "127.0.0.1", () => console.log(`IRON OS web: http://127.0.0.1:${port}/`));
