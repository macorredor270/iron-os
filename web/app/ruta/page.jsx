import { Map } from "lucide-react";
import Link from "next/link";
import Window from "@/components/Window";
import StepList from "@/components/StepList";
import { ProgressMeters, Track, Goals } from "@/components/Roadmap";
import { site, stepLinks, progress } from "@/lib/site.mjs";
import { docRoute } from "@/lib/markdown.mjs";

export const metadata = { title: "Hoja de ruta" };

export default async function Road() {
  const { plan } = site();
  const links = await stepLinks();
  const p = progress(plan);
  return (
    <Window id="ruta" title="Hoja de ruta — docs/PLAN.md" icon={<Map size={16} strokeWidth={2.25} aria-hidden="true" />} heading="h1" close="/">
      <div className="body">
        <ProgressMeters p={p} total={plan.steps.length} />
        <Track plan={plan} p={p} links={links} />
        <h2 className="sub">Objetivos finales</h2>
        <Goals plan={plan} links={links} />
        <h2 className="sub">Orden de trabajo</h2>
        <StepList steps={plan.steps} links={links} current={p.current?.number} />
        <p className="hint">Cada paso abre su sección en el <Link href={docRoute("docs/PLAN.md")}>plan maestro</Link>.</p>
      </div>
    </Window>
  );
}
