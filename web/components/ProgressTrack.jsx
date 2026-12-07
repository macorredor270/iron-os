"use client";
// The roadmap bar: one segment per step of docs/PLAN.md, sized by estimated
// hours (or equal, one per step), with objective flags, the "you are here"
// marker, the Claude Code goal line, an hour axis and a detail card.
import Link from "next/link";
import { useMemo, useState } from "react";
import { AnimatePresence, motion, useReducedMotion } from "motion/react";
import { Target, MapPin, Clock3 } from "lucide-react";
import { StateChip, cleanState } from "./StateChip";

const middle = (s) => (s.hours[0] + s.hours[1]) / 2;
const fraction = (s) => {
  if (s.done) return 1;
  const [d, p, n] = s.parts;
  return n ? (d + p * 0.5) / n : 0;
};
const ascii = (f, w = 20) => "█".repeat(Math.round(f * w)) + "░".repeat(w - Math.round(f * w));
const fmt = (n) => Math.round(n).toLocaleString("es-ES", { useGrouping: "always" });

export default function ProgressTrack({ steps, objectives, links, goalKey = "H12" }) {
  const reduce = useReducedMotion();
  const [mode, setMode] = useState("hours");
  const [hover, setHover] = useState(null);

  const layout = useMemo(() => {
    const weight = (s) => (mode === "hours" ? middle(s) : 1);
    const total = steps.reduce((a, s) => a + weight(s), 0);
    let at = 0;
    const segs = steps.map((s) => {
      const w = (weight(s) / total) * 100;
      const seg = { step: s, left: at, width: w, f: fraction(s) };
      at += w;
      return seg;
    });
    return { segs, byKey: Object.fromEntries(segs.map((g) => [g.step.key, g])) };
  }, [steps, mode]);

  const hoursTotal = steps.reduce((a, s) => a + middle(s), 0);
  const hoursDone = steps.reduce((a, s) => a + middle(s) * fraction(s), 0);
  const current = steps.find((s) => !s.done);
  const cur = current && layout.byKey[current.key];
  const goal = layout.byKey[goalKey];
  const goalEnd = goal ? goal.left + goal.width : null;
  const nextObjective = objectives.find((o) => !o.done);

  // Objective markers, numbered like the cards below; close ones stack up.
  const flags = useMemo(() => {
    const placed = [];
    objectives.forEach((o, i) => {
      const g = layout.byKey[o.step];
      const at = g ? g.left + g.width : 100;
      let lane = 0;
      while (placed.some((p) => p.lane === lane && Math.abs(p.at - at) < 2.6)) lane += 1;
      placed.push({ o, n: i + 1, at, lane });
    });
    return placed;
  }, [objectives, layout]);
  const lanes = Math.max(1, ...flags.map((f) => f.lane + 1));

  // Hour axis: ticks every 250 h, placed through the segments.
  const ticks = useMemo(() => {
    const out = [];
    for (let h = 0; h <= hoursTotal; h += 250) {
      let acc = 0;
      let pos = 100;
      for (const g of layout.segs) {
        const m = middle(g.step);
        if (acc + m >= h) { pos = g.left + ((h - acc) / m) * g.width; break; }
        acc += m;
      }
      out.push({ h, pos });
    }
    return out;
  }, [layout, hoursTotal]);

  const shown = hover ?? current;
  const showG = shown && layout.byKey[shown.key];

  return (
    <div className="pt">
      <div className="pt-head">
        <div className="pt-sum">
          <Clock3 size={14} aria-hidden="true" />
          <span><b>{fmt(hoursDone)}</b> de ~{fmt(hoursTotal)} horas estimadas</span>
          <span className="pt-pct">{((hoursDone / hoursTotal) * 100).toFixed(1).replace(".", ",")} %</span>
        </div>
        <div className="tabs pt-mode" role="group" aria-label="Escala de la barra">
          <button type="button" className={`btn${mode === "hours" ? " on" : ""}`} aria-pressed={mode === "hours"} onClick={() => setMode("hours")}>Por horas</button>
          <button type="button" className={`btn${mode === "steps" ? " on" : ""}`} aria-pressed={mode === "steps"} onClick={() => setMode("steps")}>Por pasos</button>
        </div>
      </div>

      <p className="pt-swipe" aria-hidden="true">← desliza la barra →</p>
      <div className="pt-scroll">
        <div className="pt-canvas">
          {/* Objective markers */}
          <div className="pt-flags" style={{ height: `${12 + lanes * 22}px` }}>
            {flags.map(({ o, n, at, lane }) => (
              <button type="button" key={o.title} title={`${n}. ${o.title}${o.done ? " (cumplido)" : ""} — paso ${o.step}`}
                className={`pt-flag${o.done ? " done" : ""}${o === nextObjective ? " next" : ""}`}
                style={{ left: `${at}%`, bottom: `${lane * 22}px` }}
                onMouseEnter={() => setHover(steps.find((s) => s.key === o.step) ?? null)} onMouseLeave={() => setHover(null)}
                onFocus={() => setHover(steps.find((s) => s.key === o.step) ?? null)} onBlur={() => setHover(null)}
                aria-label={`Objetivo ${n}: ${o.title}`}>
                <span className="pt-flag-n">{o.done ? "✓" : n}</span>
                <span className="pt-flag-pole" style={{ height: `${8 + lane * 22}px` }} />
              </button>
            ))}
          </div>

          {/* The bar */}
          <div className="pt-bar" role="list" aria-label="Pasos de la hoja de ruta">
            {layout.segs.map((g) => {
              const s = g.step;
              const isCur = s === current;
              return (
                <div key={s.number} role="listitem" className="pt-cell" style={{ left: `${g.left}%`, width: `${g.width}%` }}>
                  <Link href={links[s.key]}
                    className={`pt-seg${s.done ? " done" : ""}${isCur ? " current" : ""}${s.highlight ? " goal" : ""}${hover === s ? " hot" : ""}`}
                    onMouseEnter={() => setHover(s)} onMouseLeave={() => setHover(null)}
                    onFocus={() => setHover(s)} onBlur={() => setHover(null)}
                    aria-label={`${s.name}: ${s.done ? "hecho" : `${Math.round(g.f * 100)} %`}, ${s.hoursText} horas`}>
                    {!s.done && g.f > 0 && <span className="pt-fill" style={{ width: `${g.f * 100}%` }} />}
                    {g.width > 3.4 && <span className="pt-lab">{s.key}</span>}
                  </Link>
                </div>
              );
            })}

            {/* Claude Code goal line */}
            {goalEnd != null && (
              <div className={`pt-goal${goalEnd > 92 ? " r" : ""}`} aria-hidden="true" style={{ left: `${goalEnd}%` }}>
                <span><Target size={11} strokeWidth={2.5} /> meta: Claude Code</span>
              </div>
            )}
            {/* You are here */}
            {cur && (
              <div className={`pt-here${cur.left + cur.width * cur.f < 6 ? " l" : cur.left + cur.width * cur.f > 94 ? " r" : ""}`} aria-hidden="true" style={{ left: `${cur.left + cur.width * Math.max(cur.f, 0.02)}%` }}>
                <span className="pt-here-tip" />
                <span className="pt-here-label"><MapPin size={11} strokeWidth={2.5} /> estás aquí</span>
              </div>
            )}
          </div>

          {/* Hour axis */}
          <div className="pt-axis" aria-hidden="true">
            {mode === "hours"
              ? ticks.map((t) => <span key={t.h} className="pt-tick" style={{ left: `${t.pos}%` }}>{t.h} h</span>)
              : layout.segs.map((g) => <span key={g.step.number} className="pt-tick" style={{ left: `${g.left + g.width / 2}%` }}>{g.step.number}</span>)}
          </div>
        </div>
      </div>

      {/* Detail card: the hovered or focused step, else the current one */}
      <div className="pt-card-wrap" aria-live="polite">
        <AnimatePresence mode="wait" initial={false}>
          {shown && (
            <motion.div key={shown.number} className={`pt-card${shown.done ? " done" : ""}`}
              initial={reduce ? false : { opacity: 0, y: 6 }} animate={{ opacity: 1, y: 0 }} exit={{ opacity: 0, y: -4 }} transition={{ duration: 0.16 }}>
              <div className="pt-card-title">
                <span>{hover ? "Paso" : "Paso actual"} {String(shown.number).padStart(2, "0")}</span>
                <span className="pt-card-h">{shown.hoursText} h</span>
              </div>
              <div className="pt-card-body">
                <strong>{shown.name}</strong>
                <p>{shown.gives}</p>
                <p className="pt-card-ascii">
                  <span>[{ascii(showG?.f ?? 0)}]</span> {Math.round((showG?.f ?? 0) * 100)} %
                  {shown.parts[2] > 0 && <span className="g"> · {shown.parts[0]}/{shown.parts[2]} subpasos{shown.parts[1] ? ` + ${shown.parts[1]} en curso` : ""}</span>}
                </p>
                <p className="pt-card-state"><StateChip state={shown.state} /> {cleanState(shown.state)}</p>
              </div>
            </motion.div>
          )}
        </AnimatePresence>
      </div>

      <div className="track-legend">
        <span><i className="k done" />hecho</span><span><i className="k part" />en curso</span><span><i className="k todo" />pendiente</span>
        <span><i className="k goalk" />meta: Claude Code</span>
        <span className="hint">Pulsa un tramo para leerlo en el plan.</span>
      </div>
    </div>
  );
}
