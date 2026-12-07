import { FolderOpen } from "lucide-react";
import Window from "@/components/Window";
import DocBrowser from "@/components/DocBrowser";
import { site } from "@/lib/site.mjs";
import { docRoute } from "@/lib/markdown.mjs";

export const metadata = { title: "Documentos" };

export default function Documents() {
  const { docs } = site();
  const list = docs.map(({ path, title, group, excerpt, words, featured }) => ({ path, title, group, excerpt, words, featured, route: docRoute(path) }));
  return (
    <Window id="documentos" title={`Documentos — ${docs.length} ficheros .md`} icon={<FolderOpen size={16} strokeWidth={2.25} aria-hidden="true" />} heading="h1" close="/">
      <div className="body"><DocBrowser docs={list} /></div>
    </Window>
  );
}
