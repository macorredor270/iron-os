// Web app manifest (name, colours and icons when installed).
export const dynamic = "force-static";

const base = process.env.NEXT_PUBLIC_BASE_PATH || "";

export default function manifest() {
  return {
    name: "IRON OS",
    short_name: "IRON OS",
    description: "Un sistema operativo propio, escrito desde cero en Rust.",
    start_url: `${base}/`,
    display: "standalone",
    background_color: "#0e1012",
    theme_color: "#0a0c0e",
    icons: [
      { src: `${base}/icon.png`, sizes: "512x512", type: "image/png" },
      { src: `${base}/apple-icon.png`, sizes: "180x180", type: "image/png" },
    ],
  };
}
