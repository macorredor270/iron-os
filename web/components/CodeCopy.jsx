"use client";
// "Copiar" buttons on the code blocks of a document.
import { useEffect } from "react";

export default function CodeCopy() {
  useEffect(() => {
    const blocks = document.querySelectorAll(".markdown pre");
    for (const pre of blocks) {
      if (pre.parentElement.classList.contains("code-wrap")) continue;
      const wrap = document.createElement("div");
      wrap.className = "code-wrap";
      const bar = document.createElement("div");
      bar.className = "code-bar";
      const lang = [...pre.classList].find((c) => c.startsWith("language-"))?.slice(9)
        || pre.querySelector("code")?.className.match(/language-(\S+)/)?.[1] || "texto";
      bar.innerHTML = `<span></span><button type="button" class="code-copy">Copiar</button>`;
      bar.firstChild.textContent = lang;
      pre.replaceWith(wrap);
      wrap.append(bar, pre);
      bar.lastChild.addEventListener("click", async (e) => {
        await navigator.clipboard?.writeText(pre.innerText);
        e.target.textContent = "¡Copiado!";
        setTimeout(() => (e.target.textContent = "Copiar"), 1400);
      });
    }
  }, []);
  return null;
}
