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

const statusClass = (s) => (s.done ? "ok" : /^🔄/.test(s.state) || s.parts[0] + s.parts[1] > 0 ? "wip" : "no");
const shortName = (name) => name.replace(/^[^—]+—\s*/, "");

export default async function Home() {
  const { plan, code, docs } = site();
  const links = await stepLinks();
  const p = progress(plan);
  return (
    <>
      <Window id="inicio" title="IRON OS · 0.1.0" icon={<Terminal size={16} strokeWidth={1.75} aria-hidden="true" />} heading="h2" className="boot">
        <div className="hero">
          <p className="hero-eyebrow">Sistema operativo · Rust · x86-64 · x86-32 · AArch64</p>
          <h1 className="hero-title">Un sistema operativo escrito desde cero en Rust.</h1>
          <p className="hero-lede">
            Cargador de arranque, kernel, entorno de rescate, shell y navegador propios: nada de Linux debajo.
            Hacia los programas hay una interfaz compatible con Linux, para que el software que ya existe se
            ejecute sin cambios. Hoy arranca en QEMU en tres arquitecturas, abre webs HTTPS reales y tiene escritorio.
          </p>
          <dl className="hero-stats">
            <div>
              <dt>Código propio</dt>
              <dd>{num(code.lines)}<small>líneas en {num(code.files)} ficheros</small></dd>
            </div>
            <div>
              <dt>Pruebas</dt>
              <dd>{num(code.tests)}<small>unitarias, más QEMU en las tres arquitecturas</small></dd>
            </div>
            <div>
              <dt>Hacia Claude Code</dt>
              <dd>{pct(p.cc)}<small>del trabajo hasta el hito H12</small></dd>
            </div>
            <div>
              <dt>Ahora</dt>
              <dd>{p.current ? <Link href={links[p.current.key]}>{p.current.key}</Link> : "Plan completo"}<small>{p.current ? shortName(p.current.name) : ""}</small></dd>
            </div>
          </dl>
          <div className="hero-status" aria-label="Estado de los pasos">
            {plan.steps.map((s) => (
              <span key={s.key} className={statusClass(s)} title={`${s.name} — ${s.done ? "hecho" : statusClass(s) === "wip" ? "en curso" : "pendiente"}`}>{s.key}</span>
            ))}
          </div>
          <Typed text="cat docs/PLAN.md" />
        </div>
      </Window>

      <Window id="ruta" title="Hoja de ruta — docs/PLAN.md" icon={<Map size={16} strokeWidth={1.75} aria-hidden="true" />}>
        <div className="body">
          <ProgressMeters p={p} />
          <Track plan={plan} links={links} />
          <h3 className="sub">Objetivos finales</h3>
          <Goals plan={plan} links={links} />
          <p className="more"><Link className="btn" href="/ruta/">Ver la hoja de ruta completa →</Link></p>
        </div>
      </Window>

      <Window id="codigo" title="Código — escrito desde cero" icon={<Code2 size={16} strokeWidth={1.75} aria-hidden="true" />}>
        <div className="body">
          <p className="lead">Todo el sistema es código propio: solo Rust <code>core</code> y <code>alloc</code>, sin bibliotecas de terceros. Líneas no vacías, contadas al generar la web.</p>
          <CodeRows code={code} parts={false} />
          <p className="more"><Link className="btn" href="/codigo/">Ver cada crate →</Link></p>
        </div>
      </Window>

      <Window id="capturas" title="Capturas — IRON OS en QEMU" icon={<ImageIcon size={16} strokeWidth={1.75} aria-hidden="true" />}>
        <div className="body"><Shots shots={SHOTS} /></div>
      </Window>

      <Window id="documentos" title="Documentos esenciales" icon={<FolderOpen size={16} strokeWidth={1.75} aria-hidden="true" />}>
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
