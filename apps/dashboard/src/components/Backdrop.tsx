/** Original local CSS-only background. No external artwork or font assets. */
export function Backdrop() {
  return (
    <div
      aria-hidden="true"
      className="pointer-events-none fixed inset-0 z-0"
      style={{
        background: "radial-gradient(ellipse at top left, var(--warm-glow), transparent 60%), var(--background-base)",
      }}
    />
  );
}
