// A persisted schedule state is not a live worker heartbeat or run result.
export type ScheduleStatus =
  | "active" | "paused" | "completed" | "failed"
  | "running" | "interrupted" | "unknown";

type StatusVariant = "secondary" | "warning" | "destructive";

export function projectScheduleStatus(state: string): {
  key: ScheduleStatus;
  variant: StatusVariant;
  showNext: boolean;
} {
  switch (state) {
    case "active": return { key: state, variant: "secondary", showNext: true };
    case "paused":
    case "running": return { key: state, variant: "warning", showNext: false };
    case "interrupted":
    case "failed": return { key: state, variant: "destructive", showNext: false };
    case "completed": return { key: state, variant: "secondary", showNext: false };
    default: return { key: "unknown", variant: "warning", showNext: false };
  }
}

export function formatScheduleTime(iso?: string | null): string {
  if (!iso) return "—";
  const date = new Date(iso);
  return Number.isFinite(date.getTime()) ? date.toLocaleString() : "—";
}
