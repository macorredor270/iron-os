"use client";
// The roadmap: one track for the operating system (steps of docs/PLAN.md sized
// by estimated hours) and a second track for the browser's phases B1–B8.
// Objective markers are a compact numbered row above the bar; markers that
// would collide are dropped (the cards below list every objective anyway).
import Link from "next/link";
import { useMemo, useState } from "react";
import { AnimatePresence, motion, useReducedMotion } from "motion/react";
import { Clock3 } from "lucide-react";
import { StateChip, cleanState } from "./StateChip";

const middle = (s) => (s.hours[0] + s.hours[1]) / 2;
const fraction = (s) => {
  if (s.done) return 1;
  const [d, p, n] = s.parts;
  return n ? (d + p * 0.5) / n : 0;
};
const fmt = (n) => Math.round(n).toLocaleString("es-ES", { useGrouping: "always" });
const phaseClass = (state) => (state === "✅" ? "done" : state === "🔄" ? "wip" : "todo");

export default function ProgressTrack({ steps, objectives, links, browser = [], goalKey = "H12" }) {
  const reduce = useReducedMotion();
  const [mode, setMode] = useState("hours");
  const [hover, setHover] = useState(null);

  // The browser is a project of its own: its 170–960 h would squash the 13
  // steps of the system, so it gets its own track.
  const system = useMemo(() => steps.filter((s) => s.key !== "Extra"), [steps]);
  const phases = browser || [];

  const layout = useMemo(() => {
    const weight = (s) => (mode === "hours" ? middle(s) : 1);
    const total = system.reduce((a, s) => a + weight(s), 0);
    let at = 0;
    const segs = system.map((s) => {
      const w = (weight(s) / total) * 100;
      const seg = { step: s, left: at, width: w, f: fraction(s) };
      at += w;
      return seg;
    });
    return { segs, byKey: Object.fromEntries(segs.map((g) => [g.step.key, g])) };
  }, [system, mode]);

  const hoursTotal = system.reduce((a, s) => a + middle(s), 0);
  const hoursDone = system.reduce((a, s) => a + middle(s) * fraction(s), 0);
  const current = system.find((s) => !s.done);
  const cur = current && layout.byKey[current.key];
  const goal = layout.byKey[goalKey];
  const goalEnd = goal ? goal.left + goal.width : null;
  const nextObjective = objectives.find((o) => !o.done);

  // One marker per objective that has room; the rest stay in the cards below.
  const flags = useMemo(() => {
    const out = [];
    let last = -100;
    objectives.forEach((o, i) => {
      const g = layout.byKey[o.step];
      if (!g) return;
      const at = g.left + g.width;
      if (at - last < 7) return;
      last = at;
      out.push({ o, n: i + 1, at });
    });
    return out;
  }, [objectives, layout]);

  // Hour axis: a tick every 50 h, skipping ones that would be clipped.
  const ticks = useMemo(() => {
    const out = [];
    for (let h = 0; h <= hoursTotal; h += 50) {
      let acc = 0;
      let pos = 100;
      for (const g of layout.segs) {
        const m = middle(g.step);
        if (acc + m >= h) { pos = g.left + ((h - acc) / m) * g.width; break; }
        acc += m;
      }
      if (pos > 95) continue;
      out.push({ h, pos });
    }
    return out;
  }, [layout, hoursTotal]);

  const shown = hover ?? current;
  const shownF = (shown && layout.byKey[shown.key]?.f) ?? 0;
  const browserDone = phases.filter((p) => p.state === "✅").length;
  const systemDone = system.filter((s) => s.done).length;
  const systemWip = system.filter((s) => !s.done && fraction(s) > 0).length;
  const systemTodo = system.length - systemDone - systemWip;
  const overallPct = hoursTotal ? (hoursDone / hoursTotal) * 100 : 0;

  return (
    <div className="pt">
      <div className="pt-head">
        <div className="pt-summary" aria-label={`${overallPct.toFixed(1).replace(".", ",")} por ciento completado`}>
          <span className="pt-summary-label">Avance del sistema</span>
          <strong>{overallPct.toFixed(1).replace(".", ",")}<small>%</small></strong>
          <span className="pt-summary-hours"><Clock3 size={13} aria-hidden="true" />{fmt(hoursDone)} / ~{fmt(hoursTotal)} h</span>
        </div>
        <div className="pt-head-right">
          <div className="pt-tally" aria-label="Estado de los hitos">
            <span><i className="k done" />{systemDone} cerrados</span>
            <span><i className="k part" />{systemWip} en curso</span>
            <span><i className="k todo" />{systemTodo} pendientes</span>
          </div>
          <div className="tabs pt-mode" role="group" aria-label="Escala de la barra">
            <button type="button" className={`btn${mode === "hours" ? " on" : ""}`} aria-pressed={mode === "hours"} onClick={() => setMode("hours")}>Por horas</button>
            <button type="button" className={`btn${mode === "steps" ? " on" : ""}`} aria-pressed={mode === "steps"} onClick={() => setMode("steps")}>Por número de pasos</button>
          </div>
        </div>
      </div>

      <p className="pt-swipe" aria-hidden="true">← desliza la barra →</p>
      <div className="pt-scroll">
        <div className="pt-canvas">
          {/* Objective markers */}
          <div className="pt-flags">
            {flags.map(({ o, n, at }) => (
              <button type="button" key={o.title} title={`${n}. ${o.title}${o.done ? " (cumplido)" : ""} — paso ${o.step}`}
                className={`pt-flag${o.done ? " done" : ""}${o === nextObjective ? " next" : ""}`}
                style={{ left: `${Math.min(at, 98.6)}%` }}
                onMouseEnter={() => setHover(system.find((s) => s.key === o.step) ?? null)} onMouseLeave={() => setHover(null)}
                onFocus={() => setHover(system.find((s) => s.key === o.step) ?? null)} onBlur={() => setHover(null)}
                aria-label={`Objetivo ${n}: ${o.title}`}>
                <span className="pt-flag-n">{o.done ? "✓" : n}</span>
                <span className="pt-flag-pole" aria-hidden="true" />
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
                    {g.width > 3.6 && <span className="pt-lab">{s.key}</span>}
                  </Link>
                </div>
              );
            })}

            {/* Claude Code goal line */}
            {goalEnd != null && <div className="pt-goal" aria-hidden="true" style={{ left: `${goalEnd}%` }} />}
            {/* You are here */}
            {cur && <div className="pt-here" aria-hidden="true" style={{ left: `${cur.left + cur.width * Math.max(cur.f, 0.015)}%` }}><span className="pt-here-tip" /></div>}
          </div>

          {/* Hour axis */}
          <div className="pt-axis" aria-hidden="true">
            {mode === "hours"
              ? ticks.map((t, i) => <span key={t.h} className={`pt-tick${i === 0 ? " first" : ""}`} style={{ left: `${t.pos}%` }}>{t.h} h</span>)
              : layout.segs.map((g) => <span key={g.step.number} className="pt-tick" style={{ left: `${g.left + g.width / 2}%` }}>{g.step.number}</span>)}
          </div>
        </div>
      </div>

      {/* The browser: its own track, by phases B1–B8 */}
      {phases.length > 0 && (
        <div className="pt-extra">
          <div className="pt-extra-head">
            <span>
              <Link href={links.Extra}>Extra · IRON Browser</Link>
              <span className="hint">motor propio, fases B1–B8</span>
            </span>
            <span className="pt-extra-count">{browserDone}/{phases.length} fases · 170–960 h</span>
          </div>
          <div className="pt-phases">
            {phases.map((p) => (
              <Link key={p.code} href={links.Extra} className={`pt-phase ${phaseClass(p.state)}`} title={`${p.code} — ${p.title}${p.state === "✅" ? " (hecha)" : p.state === "🔄" ? " (en curso)" : " (pendiente)"}`}>
                {p.code}
              </Link>
            ))}
          </div>
        </div>
      )}

      {/* Detail card: the hovered or focused step, else the current one */}
      <div className="pt-card-wrap" aria-live="polite">
        <AnimatePresence mode="wait" initial={false}>
          {shown && (
            <motion.div key={shown.number} className="pt-card"
              initial={reduce ? false : { opacity: 0, y: 6 }} animate={{ opacity: 1, y: 0 }} exit={{ opacity: 0, y: -4 }} transition={{ duration: 0.16 }}>
              <div className="pt-card-title">
                <span>{hover ? "Paso" : "Paso actual"} {String(shown.number).padStart(2, "0")}</span>
                <span className="pt-card-h">{shown.hoursText} h</span>
              </div>
              <div className="pt-card-body">
                <strong>{shown.name}</strong>
                <p>{shown.gives}</p>
                <div className="pt-card-meter" aria-hidden="true"><i style={{ width: `${Math.round(shownF * 100)}%` }} /></div>
                <p className="pt-card-meta">
                  {Math.round(shownF * 100)} %
                  {shown.parts[2] > 0 && <> · {shown.parts[0]}/{shown.parts[2]} subpasos{shown.parts[1] ? ` + ${shown.parts[1]} en curso` : ""}</>}
                </p>
                <p className="pt-card-state"><StateChip state={shown.state} /> {cleanState(shown.state)}</p>
              </div>
            </motion.div>
          )}
        </AnimatePresence>
      </div>

      <div className="track-legend">
        <span><i className="k done" />hecho</span>
        <span><i className="k part" />en curso</span>
        <span><i className="k todo" />pendiente</span>
        <span><i className="k goalk" />meta: Claude Code</span>
        <span><i className="k herek" />estás aquí</span>
        <span className="hint">Pulsa un tramo para leerlo en el plan.</span>
      </div>
      <p className="pt-note">Las horas de H10 y H16 son las que quedan en el plan; el resto son estimaciones totales.</p>
    </div>
  );
}
