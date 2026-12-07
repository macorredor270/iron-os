// Static export for GitHub Pages. NEXT_BASE_PATH is the Pages path
// (e.g. /iron-os); empty for `npm run dev` and local previews.
const basePath = process.env.NEXT_BASE_PATH || "";

/** @type {import('next').NextConfig} */
export default {
  output: "export",
  trailingSlash: true,
  basePath,
  images: { unoptimized: true },
  env: { NEXT_PUBLIC_BASE_PATH: basePath },
  // The site reads ../ (the repository) at build time.
  turbopack: { root: import.meta.dirname },
};
