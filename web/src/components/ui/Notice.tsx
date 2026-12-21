import { CircleAlert, CircleCheck } from "lucide-react";
import type { ReactNode } from "react";

export function Notice({ children, success = false }: { children: ReactNode; success?: boolean }) {
  const Icon = success ? CircleCheck : CircleAlert;
  return (
    <p role={success ? "status" : "alert"} className={`flex items-start gap-2 rounded-lg border px-3 py-2.5 text-sm motion-safe:animate-enter ${success ? "border-emerald-100 bg-emerald-50 text-emerald-900" : "border-amber-200 bg-amber-50 text-amber-950"}`}>
      <Icon aria-hidden="true" className="mt-0.5 size-4 shrink-0" />
      <span>{children}</span>
    </p>
  );
}
