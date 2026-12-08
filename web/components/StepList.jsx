"use client";
// The work order, filterable (all / pending / done).
import Link from "next/link";
import { useState } from "react";
import { StateChip, cleanState } from "./StateChip";

const FILTERS = [["all", "Todos"], ["todo", "Pendientes"], ["done", "Hechos"]];

export default function StepList({ steps, links, current }) {
  const [filter, setFilter] = useState("all");
  const shown = steps.filter((s) => filter === "all" || (filter === "done") === s.done);
  return (
    <>
      <div className="tabs" role="group" aria-label="Filtrar pasos">
        {FILTERS.map(([k, label]) => (
          <button key={k} type="button" className={`btn${filter === k ? " on" : ""}`} aria-pressed={filter === k} onClick={() => setFilter(k)}>{label}</button>
        ))}
      </div>
      <ol className="steps">
        {shown.map((s) => {
          const [d, part, n] = s.parts;
          const f = s.done ? 1 : n ? (d + part * 0.5) / n : 0;
          const unit = /\d$/.test(s.hoursText) ? " h" : "";
          return (
            <li key={s.number} className={`step${s.done ? " done" : s.number === current ? " current" : ""}`}>
              <Link href={links[s.key]}>
                <span className="num">{String(s.number).padStart(2, "0")}</span>
                <span className="name">{s.name}</span>
                <span className="mini" aria-hidden="true"><i style={{ width: `${Math.round(f * 100)}%` }} /></span>
                <span className="gives">{s.gives} <span className="g">· {s.hoursText}{unit}{n ? ` · ${d}/${n} completas${part ? ` + ${part} en curso` : ""}` : ""}</span></span>
                <span className="state"><StateChip state={s.state} /> {cleanState(s.state)}</span>
              </Link>
            </li>
          );
        })}
      </ol>
    </>
  );
}
