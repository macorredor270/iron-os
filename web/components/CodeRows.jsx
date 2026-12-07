// Lines of code per component (and per crate), as bars.
import { num, plural } from "@/lib/site.mjs";
import { TREE } from "@/lib/markdown.mjs";

export default function CodeRows({ code, parts = true }) {
  const max = Math.max(...code.areas.map((a) => a.lines));
  const bar = (n) => <div className="cbar"><i style={{ width: `${(n / max) * 100}%` }} /></div>;
  return (
    <div className="code-list">
      {code.areas.map((a) => (
        <div key={a.name}>
          <div className="crow">
            <a className="nm" href={TREE + a.link} rel="noopener">{a.name}<span className="ab">{a.about}</span></a>
            {bar(a.lines)}
            <span className="num">{num(a.lines)}<small>{plural(a.files, "fichero", "ficheros")} · {plural(a.tests, "prueba", "pruebas")}</small></span>
          </div>
          {parts && a.parts.map((c) => (
            <div className="crow part" key={c.name}>
              <a className="nm" href={TREE + c.link} rel="noopener">{c.name}</a>
              {bar(c.lines)}
              <span className="num">{num(c.lines)}<small>{plural(c.tests, "prueba", "pruebas")}</small></span>
            </div>
          ))}
        </div>
      ))}
    </div>
  );
}
