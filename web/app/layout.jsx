import "@fontsource/jetbrains-mono/400.css";
import "@fontsource/jetbrains-mono/700.css";
import "@fontsource/silkscreen/400.css";
import "./globals.css";
import TopBar from "@/components/TopBar";
import { site } from "@/lib/site.mjs";
import { REPO } from "@/lib/markdown.mjs";

export const metadata = {
  title: { default: "IRON OS — un sistema operativo propio en Rust", template: "%s · IRON OS" },
  description: "IRON OS: sistema operativo escrito desde cero en Rust para x86-64, x86-32 y AArch64, con navegador propio. Hoja de ruta, código y documentación.",
};
export const viewport = { themeColor: "#000000" };

export default function RootLayout({ children }) {
  const { commit } = site();
  return (
    <html lang="es">
      <body>
        <a className="skip" href="#main">Saltar al contenido</a>
        <TopBar />
        <main className="desk" id="main">{children}</main>
        <footer className="foot">
          IRON OS · GPL-3.0 · «IRON» es una marca
          {commit && <> · versión <a href={`${REPO}/commit/${commit.hash}`}>{commit.hash}</a> del {commit.date}</>}
          {" "}· web hecha con Next.js a partir de los <code>.md</code> del repositorio
        </footer>
      </body>
    </html>
  );
}
