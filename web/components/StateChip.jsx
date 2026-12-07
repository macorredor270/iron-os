// Status of a step as a small tag instead of the emoji used in PLAN.md.
export const cleanState = (s) => s.replace(/`/g, "").replace(/^(✅|🔄|⏳)\s*/u, "");

export function StateChip({ state }) {
  const [cls, label] = state.startsWith("✅") ? ["ok", "hecho"] : state.startsWith("🔄") ? ["wip", "en curso"] : ["todo", "pendiente"];
  return <span className={`chip ${cls}`}>{label}</span>;
}
