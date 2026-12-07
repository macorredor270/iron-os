// A window of the IRON OS desktop: title bar, close box, content.
// It opens with a short scale-and-fade (CSS, so it needs no JavaScript).
import Link from "next/link";
import { X } from "lucide-react";

export default function Window({ id, title, icon, close, heading = "h2", className = "", children }) {
  const H = heading;
  const titleId = `${id || "w"}-title`;
  return (
    <section id={id} className={`window ${className}`} aria-labelledby={titleId}>
      <div className="title">
        {icon}
        <H id={titleId}>{title}</H>
        {close ? (
          <Link className="close" href={close} aria-label="Cerrar"><X size={15} strokeWidth={3} /></Link>
        ) : (
          <span className="close" aria-hidden="true"><X size={15} strokeWidth={3} /></span>
        )}
      </div>
      {children}
    </section>
  );
}
