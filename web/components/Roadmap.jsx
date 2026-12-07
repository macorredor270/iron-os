// Roadmap pieces shared by the home page and /ruta/ (server components).
import Link from "next/link";
import { pct, num } from "@/lib/site.mjs";
import ProgressTrack from "./ProgressTrack";

export function Meters({ items }) {
  return (
    <div className="meters">
      {items.map(([v, l]) => (
        <div className="meter" key={l}><span className="v">{v}</span><span className="l">{l}</span></div>
      ))}
    </div>
  );
}

export function ProgressMeters({ p, total }) {
  return <Meters items={[
    [pct(p.cc), "hacia Claude Code"],
    [`${num(p.left[0])}–${num(p.left[1])}`, "horas que faltan hasta Claude Code"],
    [pct(p.all), "del plan completo"],
    [`${p.closed} / ${total}`, "pasos cerrados"],
  ]} />;
}

export function Track({ plan, links }) {
  const steps = plan.steps.map(({ number, key, name, gives, hours, hoursText, state, done, parts, highlight }) =>
    ({ number, key, name, gives, hours, hoursText, state, done, parts, highlight }));
  return <ProgressTrack steps={steps} objectives={plan.objectives} links={links} />;
}

export function Goals({ plan, links }) {
  const next = plan.objectives.find((o) => !o.done);
  return (
    <ul className="goals">
      {plan.objectives.map((o, i) => (
        <li key={o.title}>
          <Link className={`goal${o.done ? " done" : o === next ? " next" : ""}`} href={links[o.step]}>
            <span className="goal-n">{o.done ? "✓" : i + 1}</span>
            <strong>{o.title.replace(/\.$/, "")}</strong>
            <small title={o.detail}>{o.detail}</small>
            <small className="st">paso {o.step}</small>
          </Link>
        </li>
      ))}
    </ul>
  );
}
