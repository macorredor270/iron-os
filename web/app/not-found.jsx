import Link from "next/link";
import { TriangleAlert } from "lucide-react";
import Window from "@/components/Window";

export default function NotFound() {
  return (
    <Window title="Error — 404" icon={<TriangleAlert size={16} strokeWidth={2.25} aria-hidden="true" />} heading="h1" close="/">
      <div className="body">
        <pre className="err"><span className="c">iron</span> <span className="y">❯</span> cat esta-pagina{"\n"}<span className="r">cat: esta-pagina: No such file or directory</span>{"\n"}<span className="c">iron</span> <span className="y">❯</span> <span className="cursor" /></pre>
        <p><Link className="btn" href="/">Volver al inicio</Link></p>
      </div>
    </Window>
  );
}
