import { FileText } from "lucide-react";
import Window from "@/components/Window";
import CodeCopy from "@/components/CodeCopy";
import { site, renderDoc } from "@/lib/site.mjs";
import { BLOB } from "@/lib/markdown.mjs";

export const dynamicParams = false;

export function generateStaticParams() {
  return site().docs.map((d) => ({ slug: d.path.replace(/\.md$/, "").split("/") }));
}

const find = async (params) => site().byPath.get(`${(await params).slug.map(decodeURIComponent).join("/")}.md`);

export async function generateMetadata({ params }) {
  const doc = await find(params);
  return { title: doc.title, description: doc.excerpt };
}

export default async function Doc({ params }) {
  const doc = await find(params);
  const { html, outline } = await renderDoc(doc);
  return (
    <Window id="doc" title={doc.title} icon={<FileText size={16} strokeWidth={2.25} aria-hidden="true" />} heading="h1" close="/documentos/" className="reader">
      <div className="doc-meta">
        <code>{doc.path}</code>
        <span>{doc.words.toLocaleString("es-ES", { useGrouping: "always" })} palabras · ~{doc.readMin} min</span>
        <a className="tbtn" href={BLOB + doc.path} rel="noopener">GitHub ↗</a>
      </div>
      <div className={`reader-layout${outline.length >= 3 ? "" : " no-toc"}`}>
        {outline.length >= 3 && (
          <nav className="toc" aria-label="Índice" data-pagefind-ignore>
            <p className="toc-t">Contenido</p>
            {outline.map((h) => <a key={h.id} className={`h${h.level}`} href={`#${h.id}`}>{h.text}</a>)}
          </nav>
        )}
        <article className="markdown" data-pagefind-body dangerouslySetInnerHTML={{ __html: html }} />
      </div>
      <CodeCopy />
    </Window>
  );
}
