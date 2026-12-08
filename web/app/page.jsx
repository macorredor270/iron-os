import Link from "next/link";
import { Terminal, Map, Code2, Image as ImageIcon, FolderOpen, FileText, Star } from "lucide-react";
import Window from "@/components/Window";
import Typed from "@/components/Typed";
import Shots from "@/components/Shots";
import CodeRows from "@/components/CodeRows";
import { ProgressMeters, Track, Goals } from "@/components/Roadmap";
import { site, stepLinks, progress, pct, num, basePath } from "@/lib/site.mjs";
import { docRoute } from "@/lib/markdown.mjs";

export const SHOTS = [
  { file: "x86_64-images", caption: "Escritorio: carpeta de imágenes (x86-64)", alt: "Escritorio de IRON OS con la carpeta de imágenes abierta", height: 768 },
  { file: "x86_64-echo", caption: "Terminal con /bin/sh (x86-64)", alt: "Ventana de terminal en el escritorio de IRON OS", height: 768 },
  { file: "aarch64-browser", caption: "IRON Browser en una ventana (AArch64)", alt: "IRON Browser como ventana del escritorio en AArch64", height: 768 },
  { file: "images-wikipedia-png-jpeg", caption: "Wikipedia con imágenes PNG y JPEG", alt: "Wikipedia con imágenes en IRON Browser", height: 720 },
  { file: "hacker-news-tables", caption: "Hacker News: layout de tablas", alt: "Hacker News maquetado con tablas en IRON Browser", height: 720 },
  { file: "google-iron-sans", caption: "Google con fuente propia suavizada y controles reales", alt: "Portada de Google en IRON Browser con IRON Sans, caja de búsqueda y botones", height: 720 },
];

export default async function Home() {
  const { plan, code, docs } = site();
  const links = await stepLinks();
  const p = progress(plan);
  const status = plan.steps.slice(0, 9).map((s) => {
    const cls = s.done ? "ok" : /^🔄/.test(s.state) || s.parts[0] + s.parts[1] > 0 ? "wip" : "no";
    return <span key={s.key} className={cls} title={s.name}>{cls === "ok" ? "✓" : cls === "wip" ? "◐" : "○"} {s.key}</span>;
  });
  return (
    <>
      <Window id="inicio" title="Terminal — IRON Shell" icon={<Terminal size={16} strokeWidth={2.25} aria-hidden="true" />} heading="h1" className="boot">
        <div className="screen">
          <div className="fetch">
            <img className="fetch-logo" src={`${basePath}/iron-logo.webp`} alt="Logo de IRON: la I es un rayo" width={360} height={120} />
            <dl className="fetch-info">
              <div className="fetch-head"><span className="w">IRON OS 0.1.0</span> <span className="g">·</span> IRON Core <span className="g">·</span> x86-64 · x86-32 · AArch64</div>
              <div className="rule" aria-hidden="true" />
              <div><dt>Qué es</dt><dd>Un sistema operativo propio, escrito desde cero en Rust</dd></div>
              <div><dt>Código</dt><dd>{num(code.lines)} líneas propias en {code.files} ficheros</dd></div>
              <div><dt>Pruebas</dt><dd>{num(code.tests)} pruebas unitarias, más arranques en QEMU</dd></div>
              <div><dt>Progreso</dt><dd>{pct(p.cc)} hacia Claude Code · {pct(p.all)} del plan</dd></div>
              <div><dt>Ahora</dt><dd>{p.current ? <Link href={links[p.current.key]}>{p.current.name}</Link> : "plan completo"}</dd></div>
              <div><dt>Estado</dt><dd className="status">{status}</dd></div>
            </dl>
          </div>
          <Typed text="cat docs/PLAN.md | head" />
        </div>
      </Window>

      <Window id="ruta" title="Hoja de ruta — docs/PLAN.md" icon={<Map size={16} strokeWidth={2.25} aria-hidden="true" />}>
        <div className="body">
          <ProgressMeters p={p} total={plan.steps.length} />
          <Track plan={plan} p={p} links={links} />
          <h3 className="sub">Objetivos finales</h3>
          <Goals plan={plan} links={links} />
          <p className="more"><Link className="btn" href="/ruta/">Ver los {plan.steps.length} pasos →</Link></p>
        </div>
      </Window>

      <Window id="codigo" title="Código — escrito desde cero" icon={<Code2 size={16} strokeWidth={2.25} aria-hidden="true" />}>
        <div className="body">
          <p className="lead">Todo el sistema es código propio: solo Rust <code>core</code> y <code>alloc</code>, sin bibliotecas de terceros. Líneas no vacías, contadas al generar la web.</p>
          <CodeRows code={code} parts={false} />
          <p className="more"><Link className="btn" href="/codigo/">Ver cada crate →</Link></p>
        </div>
      </Window>

      <Window id="capturas" title="Capturas — IRON OS en QEMU" icon={<ImageIcon size={16} strokeWidth={2.25} aria-hidden="true" />}>
        <div className="body"><Shots shots={SHOTS} /></div>
      </Window>

      <Window id="documentos" title="Documentos esenciales" icon={<FolderOpen size={16} strokeWidth={2.25} aria-hidden="true" />}>
        <div className="body">
          <ul className="files">
            {docs.filter((d) => d.featured).map((d) => (
              <li key={d.path}>
                <Link className="file" href={docRoute(d.path)}>
                  <FileText className="ic" size={16} aria-hidden="true" />
                  <span className="t">{d.title}<Star className="star" size={12} aria-label="esencial" /></span>
                  <span className="m">{d.words.toLocaleString("es-ES", { useGrouping: "always" })} palabras</span>
                  <span className="x"><span className="p">{d.path}</span>{d.excerpt && <> — {d.excerpt}</>}</span>
                </Link>
              </li>
            ))}
          </ul>
          <p className="more"><Link className="btn" href="/documentos/">Los {docs.length} documentos →</Link></p>
        </div>
      </Window>
    </>
  );
}
