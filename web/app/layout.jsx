import "@fontsource/jetbrains-mono/400.css";
import "@fontsource/jetbrains-mono/700.css";
import "./globals.css";
import TopBar from "@/components/TopBar";
import { site, basePath } from "@/lib/site.mjs";
import { REPO } from "@/lib/markdown.mjs";

const title = { default: "IRON OS — un sistema operativo propio en Rust", template: "%s · IRON OS" };
const description = "IRON OS: sistema operativo escrito desde cero en Rust para x86-64, x86-32 y AArch64, con navegador propio. Hoja de ruta, código y documentación.";
const shot = `${basePath}/capturas/x86_64-images.webp`;

export const metadata = {
  metadataBase: new URL("https://macorredor270.github.io"),
  title,
  description,
  applicationName: "IRON OS",
  openGraph: {
    type: "website",
    locale: "es_ES",
    siteName: "IRON OS",
    title: title.default,
    description,
    url: `${basePath}/`,
    images: [{ url: shot, width: 1024, height: 768, alt: "Escritorio de IRON OS con una terminal y el navegador" }],
  },
  twitter: {
    card: "summary_large_image",
    title: title.default,
    description,
    images: [shot],
  },
};
export const viewport = { themeColor: "#0a0c0e" };

export default function RootLayout({ children }) {
  const { commit } = site();
  return (
    <html lang="es" data-scroll-behavior="smooth">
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
