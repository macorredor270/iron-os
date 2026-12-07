"use client";
// The top bar of iron-desktop: logo, launchers, clock.
import Link from "next/link";
import { usePathname } from "next/navigation";
import { useEffect, useState } from "react";
import { Terminal, Map, Code2, FolderOpen, GitBranch } from "lucide-react";

const base = process.env.NEXT_PUBLIC_BASE_PATH || "";
const ITEMS = [
  ["/", "Inicio", Terminal],
  ["/ruta/", "Hoja de ruta", Map],
  ["/codigo/", "Código", Code2],
  ["/documentos/", "Documentos", FolderOpen],
];

function Clock() {
  const [now, setNow] = useState("");
  useEffect(() => {
    const tick = () => {
      const d = new Date();
      setNow(`${String(d.getUTCHours()).padStart(2, "0")}:${String(d.getUTCMinutes()).padStart(2, "0")} UTC`);
    };
    tick();
    const id = setInterval(tick, 10_000);
    return () => clearInterval(id);
  }, []);
  return <span className={`bar-clock${now ? "" : " wait"}`} aria-label="Hora UTC">{now || "00:00 UTC"}</span>;
}

export default function TopBar() {
  const path = usePathname();
  const active = (href) => (href === "/" ? path === "/" : path.startsWith(href) || (href === "/documentos/" && path.startsWith("/doc/")));
  return (
    <header className="bar">
      <Link className="bar-logo" href="/" aria-label="IRON OS, inicio">
        <img src={`${base}/iron-logo.webp`} alt="IRON" width={90} height={30} />
      </Link>
      <nav className="bar-items" aria-label="Secciones">
        {ITEMS.map(([href, label, Icon]) => (
          <Link key={href} href={href} className={`bar-btn${active(href) ? " on" : ""}`} aria-current={active(href) ? "page" : undefined}>
            <Icon size={15} strokeWidth={2.25} aria-hidden="true" />
            <span>{label}</span>
          </Link>
        ))}
        <a className="bar-btn" href="https://github.com/macorredor270/iron-os" rel="noopener">
          <GitBranch size={15} strokeWidth={2.25} aria-hidden="true" />
          <span>GitHub</span>
        </a>
      </nav>
      <Clock />
    </header>
  );
}
