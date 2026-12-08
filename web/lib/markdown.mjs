// Markdown of the repository's documents to HTML with unified: GitHub
// Flavored Markdown, the raw HTML the READMEs use (sanitized), heading ids,
// Shiki highlighting and links rewritten into the site.

import { unified } from "unified";
import remarkParse from "remark-parse";
import remarkGfm from "remark-gfm";
import remarkRehype from "remark-rehype";
import rehypeRaw from "rehype-raw";
import rehypeSanitize, { defaultSchema } from "rehype-sanitize";
import rehypeSlug from "rehype-slug";
import rehypeShiki from "@shikijs/rehype";
import rehypeStringify from "rehype-stringify";
import { visit } from "unist-util-visit";

export const REPO = "https://github.com/macorredor270/iron-os";
export const BLOB = `${REPO}/blob/main/`;
export const TREE = `${REPO}/tree/main/`;
export const RAW = "https://raw.githubusercontent.com/macorredor270/iron-os/main/";

/** Site route of a document: docs/PLAN.md -> /doc/docs/PLAN/ */
export const docRoute = (path) => `/doc/${path.replace(/\.md$/, "")}/`;

const schema = {
  ...defaultSchema,
  // Keep ids as written (rehype-slug adds them after sanitizing).
  clobberPrefix: "",
  attributes: {
    ...defaultSchema.attributes,
    p: [...(defaultSchema.attributes.p || []), "align"],
    img: [...(defaultSchema.attributes.img || []), "width", "height", "align"],
    code: [...(defaultSchema.attributes.code || []), ["className", /^language-./]],
  },
};

// Absolute targets (a scheme such as https:, mailto: or data:, or a
// protocol-relative //host): leave them exactly as written.
const EXTERNAL = /^(?:[a-z][a-z0-9+.-]*:|\/\/)/i;

function resolve(base, href) {
  const [raw, hash] = href.split("#");
  const parts = base.includes("/") ? base.split("/").slice(0, -1) : [];
  for (const part of raw.split("/")) {
    if (!part || part === ".") continue;
    if (part === "..") parts.pop();
    else parts.push(part);
  }
  return { path: parts.join("/"), hash: hash ? `#${hash}` : "" };
}

/** Rewrites relative links and images, and collects the h2/h3 outline. */
function sitePaths({ path, docs, basePath, outline }) {
  return () => (tree) => {
    const tables = [];
    visit(tree, "element", (node) => {
      const p = node.properties || {};
      if (node.tagName === "a" && typeof p.href === "string") {
        if (EXTERNAL.test(p.href)) {
          p.rel = ["noopener"];
        } else if (!p.href.startsWith("#") && !p.href.startsWith("/")) {
          const t = resolve(path, p.href);
          p.href = docs.has(t.path) ? basePath + docRoute(t.path) + t.hash : BLOB + t.path + t.hash;
        }
      }
      // Only repository-relative images are rewritten: data: URLs, absolute
      // paths and //host must reach the browser untouched.
      if (node.tagName === "img" && typeof p.src === "string" && !EXTERNAL.test(p.src) && !p.src.startsWith("/")) {
        const t = resolve(path, p.src);
        p.src = t.path === "assets/logo/iron-logo.png"
          ? `${basePath}/iron-logo.webp`
          : t.path === "assets/imagenes/iron-logo.png"
            ? `${basePath}/imagenes/iron-logo.png`
            : RAW + t.path;
        p.loading = "lazy";
      }
      if (node.tagName === "table") tables.push(node);
      if ((node.tagName === "h2" || node.tagName === "h3") && p.id) {
        outline.push({ level: Number(node.tagName[1]), id: p.id, text: text(node) });
      }
    });
    // Wide tables scroll inside their own box.
    for (const node of tables) {
      const table = { ...node };
      node.tagName = "div";
      node.properties = { className: ["table-wrap"] };
      node.children = [table];
    }
  };
}

const text = (node) => node.type === "text" ? node.value : (node.children || []).map(text).join("");

export async function renderMarkdown(body, { path, docs, basePath = "" }) {
  const outline = [];
  const file = await unified()
    .use(remarkParse)
    .use(remarkGfm)
    .use(remarkRehype, { allowDangerousHtml: true })
    .use(rehypeRaw)
    .use(rehypeSanitize, schema)
    .use(rehypeSlug)
    .use(sitePaths({ path, docs, basePath, outline }))
    .use(rehypeShiki, { theme: "vitesse-black", lazy: true, fallbackLanguage: "text", addLanguageClass: true })
    .use(rehypeStringify)
    .process(body);
  return { html: String(file), outline };
}
