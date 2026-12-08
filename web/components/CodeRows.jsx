// Organized inventory of the repository: search, sort and component totals.
"use client";
import { useMemo, useState } from "react";
import { Search, SlidersHorizontal } from "lucide-react";
const num = (n) => n.toLocaleString("es-ES", { useGrouping: "always" });
const plural = (n, one, many) => `${num(n)} ${n === 1 ? one : many}`;
const TREE = "https://github.com/macorredor270/iron-os/tree/main/";

export default function CodeRows({ code, parts = true }) {
  const [query, setQuery] = useState("");
  const [sort, setSort] = useState("lines");
  const folded = (value) => value.toLowerCase().normalize("NFD").replace(/[̀-ͯ]/g, "");
  const areas = useMemo(() => {
    const q = folded(query.trim());
    const list = code.areas.filter((a) => !q || folded(`${a.name} ${a.about} ${a.parts.map((p) => p.name).join(" ")}`).includes(q));
    return [...list].sort((a, b) => sort === "name" ? a.name.localeCompare(b.name, "es") : sort === "tests" ? b.tests - a.tests : b.lines - a.lines);
  }, [code.areas, query, sort]);
  const max = Math.max(...areas.map((a) => a.lines), 1);
  const bar = (n) => <div className="cbar" role="meter" aria-label={`${Math.round(n / max * 100)} por ciento respecto al área mayor`} aria-valuemin="0" aria-valuemax="100" aria-valuenow={Math.round(n / max * 100)}><i style={{ width: `${(n / max) * 100}%` }} /></div>;
  return (
    <>
      <div className="code-tools">
        <label className="field"><Search size={15} aria-hidden="true" /><input type="search" value={query} onChange={(e) => setQuery(e.target.value)} placeholder="Filtrar áreas o crates…" aria-label="Filtrar código" /></label>
        <label className="code-sort"><SlidersHorizontal size={14} aria-hidden="true" /><span>Ordenar</span><select value={sort} onChange={(e) => setSort(e.target.value)}><option value="lines">Por líneas</option><option value="tests">Por pruebas</option><option value="name">Por nombre</option></select></label>
      </div>
      <p className="hint code-count" aria-live="polite">{areas.length} de {code.areas.length} áreas</p>
      <div className="code-list">
        {areas.map((a) => (
          <div key={a.name}>
            <div className="crow">
              <a className="nm" href={TREE + a.link} rel="noopener" target="_blank">{a.name}<span className="ab">{a.about}</span></a>
              {bar(a.lines)}
              <span className="num">{num(a.lines)}<small>{plural(a.files, "fichero", "ficheros")} · {plural(a.tests, "prueba", "pruebas")}</small></span>
            </div>
            {parts && a.parts.map((c) => (
              <div className="crow part" key={c.name}>
                <a className="nm" href={TREE + c.link} rel="noopener" target="_blank">{c.name}</a>
                {bar(c.lines)}
                <span className="num">{num(c.lines)}<small>{plural(c.tests, "prueba", "pruebas")}</small></span>
              </div>
            ))}
          </div>
        ))}
      </div>
      {!areas.length && <p className="hint">Ningún área coincide con la búsqueda.</p>}
    </>
  );
}
