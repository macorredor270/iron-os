"use client";
// The shell prompt of the boot screen, typing a command.
import { useEffect, useState } from "react";

export default function Typed({ text }) {
  const [shown, setShown] = useState("");
  useEffect(() => {
    if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) return setShown(text);
    let i = 0;
    const id = setInterval(() => {
      i += 1;
      setShown(text.slice(0, i));
      if (i >= text.length) clearInterval(id);
    }, 70);
    return () => clearInterval(id);
  }, [text]);
  return (
    <p className="prompt">
      <span className="c">iron</span> <span className="y">❯</span> <span>{shown}</span>
      <span className="cursor" aria-hidden="true" />
    </p>
  );
}
