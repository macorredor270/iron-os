import { Code2 } from "lucide-react";
import Window from "@/components/Window";
import CodeRows from "@/components/CodeRows";
import { Meters } from "@/components/Roadmap";
import { site, num } from "@/lib/site.mjs";

export const metadata = { title: "Código" };

export default function Code() {
  const { code } = site();
  return (
    <Window id="codigo" title="Código — escrito desde cero" icon={<Code2 size={16} strokeWidth={2.25} aria-hidden="true" />} heading="h1" close="/">
      <div className="body">
        <p className="lead">IRON OS no usa bibliotecas de terceros: el kernel, la red, TLS, los decodificadores de imagen, el navegador y su motor de JavaScript están escritos en este repositorio. Solo se usan <code>core</code> y <code>alloc</code> de Rust (y <code>std</code> en las herramientas para Linux); GRUB y glibc aparecen únicamente en pruebas.</p>
        <Meters items={[[num(code.lines), "líneas de código propias"], [num(code.files), "ficheros"], [num(code.tests), "pruebas unitarias (#[test])"], ["3", "arquitecturas probadas en QEMU"]]} />
        <CodeRows code={code} />
        <p className="langs">Por lenguaje: {code.languages.map(([l, n]) => `${l} ${num(n)}`).join(" · ")}.</p>
      </div>
    </Window>
  );
}
