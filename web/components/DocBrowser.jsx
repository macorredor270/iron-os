"use client";
// File manager over every .md: folder tabs, and a search that filters titles
// at once and searches inside the texts with Pagefind (built after `next build`).
import Link from "next/link";
import { useEffect, useMemo, useRef, useState } from "react";
import { FileText, Search, Star } from "lucide-react";

const base = process.env.NEXT_PUBLIC_BASE_PATH || "";
const fold = (t) => t.toLowerCase().normalize("NFD").replace(/[̀-ͯ]/g, "");
const LABELS = { "raíz": "Raíz" };

async function loadPagefind() {
  try {
    const url = `${base}/pagefind/pagefind.js`;
    const pf = await import(/* webpackIgnore: true */ /* turbopackIgnore: true */ url);
    await pf.options({ baseUrl: `${base}/` });
    return pf;
  } catch {
    return null; // `npm run dev`: there is no index before a build
  }
}

export default function DocBrowser({ docs }) {
  const [group, setGroup] = useState("all");
  const [query, setQuery] = useState("");
  const [hits, setHits] = useState(null); // route -> excerpt HTML
  const pagefind = useRef(null);
  const input = useRef(null);

  const groups = useMemo(() => [...new Set(docs.map((d) => d.group))], [docs]);

  useEffect(() => {
    const onKey = (e) => {
      if (e.key === "/" && document.activeElement !== input.current) {
        e.preventDefault();
        input.current?.focus();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  useEffect(() => {
    const q = query.trim();
    if (q.length < 2) return setHits(null);
    let stale = false;
    const t = setTimeout(async () => {
      pagefind.current ??= await loadPagefind();
      if (!pagefind.current || stale) return;
      const search = await pagefind.current.search(q);
      const data = await Promise.all(search.results.slice(0, 40).map((r) => r.data()));
      if (stale) return;
      const map = new Map();
      for (const d of data) map.set(new URL(d.url, location.origin).pathname.replace(base, ""), d.excerpt);
      setHits(map);
    }, 120);
    return () => { stale = true; clearTimeout(t); };
  }, [query]);

  const q = fold(query.trim());
  const list = docs.filter((d) => {
    if (group !== "all" && d.group !== group) return false;
    if (!q) return true;
    return fold(`${d.title} ${d.path} ${d.excerpt}`).includes(q) || hits?.has(d.route);
  });
  if (hits) list.sort((a, b) => (hits.has(b.route) ? 1 : 0) - (hits.has(a.route) ? 1 : 0));

  return (
    <>
      <div className="toolbar">
        <label className="field">
          <Search size={15} aria-hidden="true" />
          <input ref={input} type="search" value={query} onChange={(e) => setQuery(e.target.value)}
            placeholder="Buscar dentro de todos los .md…" aria-label="Buscar en los documentos" autoComplete="off" />
          <kbd>/</kbd>
        </label>
        <div className="tabs" role="group" aria-label="Carpeta">
          {["all", ...groups].map((g) => (
            <button key={g} type="button" className={`btn${group === g ? " on" : ""}`} aria-pressed={group === g} onClick={() => setGroup(g)}>
              {g === "all" ? "Todos" : LABELS[g] || g}
              <span className="n">{g === "all" ? docs.length : docs.filter((d) => d.group === g).length}</span>
            </button>
          ))}
        </div>
      </div>
      <p className="hint" aria-live="polite">{list.length} de {docs.length} documentos{q && hits ? " · búsqueda en el texto completo" : ""}</p>
      <ul className="files">
        {list.map((d) => (
          <li key={d.path}>
            <Link className="file" href={d.route}>
              <FileText className="ic" size={16} aria-hidden="true" />
              <span className="t">{d.title}{d.featured && <Star className="star" size={12} aria-label="esencial" />}</span>
              <span className="m">{d.words.toLocaleString("es-ES", { useGrouping: "always" })} palabras</span>
              <span className="x">
                <span className="p">{d.path}</span>
                {hits?.get(d.route)
                  ? <> — <span dangerouslySetInnerHTML={{ __html: hits.get(d.route) }} /></>
                  : d.excerpt && <> — {d.excerpt}</>}
              </span>
            </Link>
          </li>
        ))}
      </ul>
      {!list.length && <p className="hint">Ningún documento coincide.</p>}
    </>
  );
}
