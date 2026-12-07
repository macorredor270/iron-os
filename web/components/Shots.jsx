"use client";
// Screenshot gallery with a lightbox window.
import { useEffect, useState } from "react";
import { AnimatePresence, motion } from "motion/react";
import { X } from "lucide-react";

const base = process.env.NEXT_PUBLIC_BASE_PATH || "";

export default function Shots({ shots }) {
  const [open, setOpen] = useState(null);
  useEffect(() => {
    if (!open) return;
    const onKey = (e) => e.key === "Escape" && setOpen(null);
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open]);
  return (
    <>
      <div className="shots">
        {shots.map((s) => (
          <figure key={s.file}>
            <motion.button type="button" className="shot" onClick={() => setOpen(s)} whileHover={{ y: -3 }} transition={{ duration: 0.15 }}>
              <img src={`${base}/capturas/${s.file}.webp`} alt={s.alt} loading="lazy" width={1024} height={s.height} />
            </motion.button>
            <figcaption>{s.caption}</figcaption>
          </figure>
        ))}
      </div>
      <AnimatePresence>
        {open && (
          <motion.div className="lightbox" onClick={() => setOpen(null)} initial={{ opacity: 0 }} animate={{ opacity: 1 }} exit={{ opacity: 0 }}>
            <motion.div
              className="window viewer"
              role="dialog"
              aria-modal="true"
              aria-label={open.caption}
              onClick={(e) => e.stopPropagation()}
              initial={{ scale: 0.94, opacity: 0 }}
              animate={{ scale: 1, opacity: 1 }}
              exit={{ scale: 0.96, opacity: 0 }}
              transition={{ duration: 0.2 }}
            >
              <div className="title">
                <h2>{open.caption}</h2>
                <button type="button" className="close" onClick={() => setOpen(null)} aria-label="Cerrar" autoFocus><X size={15} strokeWidth={3} /></button>
              </div>
              <img src={`${base}/capturas/${open.file}.webp`} alt={open.alt} />
            </motion.div>
          </motion.div>
        )}
      </AnimatePresence>
    </>
  );
}
