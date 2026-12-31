import { useEffect, useRef, useState } from "react";
import { Clock } from "lucide-react";
import { H2 } from "@/components/ds";
import { api } from "@/lib/api";
import type { CronJob } from "@/lib/api";
import { projectScheduleStatus, formatScheduleTime } from "@/lib/cronStatus";
import { Card, CardContent } from "@/components/ui/card";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { useI18n } from "@/i18n";

export default function CronPage() {
  const [jobs, setJobs] = useState<CronJob[]>([]);
  const [status, setStatus] = useState<"idle" | "loading" | "ready" | "unavailable">("idle");
  const request = useRef<AbortController | null>(null);
  const { t } = useI18n();

  useEffect(() => () => {
    request.current?.abort();
    request.current = null;
  }, []);

  // Explicit snapshot only: no polling, no live execution implication, no stale
  // rows after a failed refresh, and no create/pause/resume/run/delete controls.
  const loadJobs = async () => {
    if (request.current) return;
    const controller = new AbortController();
    request.current = controller;
    setJobs([]);
    setStatus("loading");
    try {
      const rows = await api.getCronJobs(controller.signal);
      if (request.current !== controller || controller.signal.aborted) return;
      if (!Array.isArray(rows)) throw new Error("Invalid schedule snapshot");
      setJobs(rows);
      setStatus("ready");
    } catch {
      if (request.current !== controller || controller.signal.aborted) return;
      setJobs([]);
      setStatus("unavailable");
    } finally {
      if (request.current === controller) request.current = null;
    }
  };

  return (
    <div className="flex flex-col gap-6">
      <Card>
        <CardContent className="py-4 space-y-3">
          <p className="text-sm">{t.cron.readOnlyNotice}</p>
          <Button onClick={loadJobs} disabled={status === "loading"}>
            {status === "loading" ? t.cron.loadingSnapshot : t.cron.loadSnapshot}
          </Button>
          {status === "unavailable" && (
            <p role="alert" className="text-sm text-destructive">{t.cron.unavailable}</p>
          )}
        </CardContent>
      </Card>
      {status === "ready" && (
        <div className="flex flex-col gap-3" aria-live="polite">
          <H2 variant="sm" className="flex items-center gap-2 text-muted-foreground">
            <Clock className="h-4 w-4" />
            {t.cron.scheduledJobs} ({jobs.length})
          </H2>
          {jobs.length === 0 && (
            <Card>
              <CardContent className="py-8 text-center text-sm text-muted-foreground">
                {t.cron.noJobs}
              </CardContent>
            </Card>
          )}
          {jobs.map((job) => {
            const projection = projectScheduleStatus(job.state);
            return (
              <Card key={job.id}>
                <CardContent className="py-4 space-y-2 min-w-0">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="font-medium text-sm truncate">{job.name || t.cron.unnamed}</span>
                    <Badge variant={projection.variant}>{t.cron.states[projection.key]}</Badge>
                  </div>
                  <p className="text-xs text-muted-foreground">{t.cron.stateNotes[projection.key]}</p>
                  <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-muted-foreground">
                    <span className="font-mono break-all">{job.schedule_display}</span>
                    <span>{t.cron.last}: {formatScheduleTime(job.last_run_at)}</span>
                    {projection.showNext && (
                      <span>{t.cron.next}: {formatScheduleTime(job.next_run_at)}</span>
                    )}
                  </div>
                </CardContent>
              </Card>
            );
          })}
        </div>
      )}
    </div>
  );
}
