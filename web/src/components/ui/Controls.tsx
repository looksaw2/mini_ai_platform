import { ChevronDown } from "lucide-react";
import type { ComponentProps } from "react";

const buttonVariants = {
  primary: "border-transparent bg-ink text-white hover:bg-forest",
  accent: "border-transparent bg-lime-accent text-ink hover:bg-lime-200",
  outline: "border-line bg-white text-ink hover:bg-canvas",
  ghost: "border-transparent text-muted hover:bg-canvas hover:text-ink",
  danger: "border-transparent text-rose-700 hover:bg-rose-50",
};

export function buttonClass(variant: keyof typeof buttonVariants = "primary", compact = false) {
  return `inline-flex shrink-0 items-center justify-center gap-2 rounded-lg border font-medium motion-safe:transition-colors focus-visible:outline-forest disabled:cursor-not-allowed disabled:opacity-50 ${compact ? "min-h-8 px-2.5 text-xs" : "min-h-10 px-4 text-sm"} ${buttonVariants[variant]}`;
}

export function Button({ variant, compact, className = "", ...props }: ComponentProps<"button"> & {
  variant?: keyof typeof buttonVariants; compact?: boolean;
}) {
  return <button className={`${buttonClass(variant, compact)} ${className}`} {...props} />;
}

export const fieldClass = "min-h-10 w-full min-w-0 rounded-lg border border-line bg-white px-3 py-2 text-sm text-ink shadow-xs placeholder:text-muted/80 disabled:opacity-50";

export function Select({ className = "", children, ...props }: ComponentProps<"select">) {
  return <span className={`relative inline-flex min-w-0 ${className}`}>
    <select {...props} className={`${fieldClass} appearance-none pr-8`}>{children}</select>
    <ChevronDown aria-hidden="true" className="pointer-events-none absolute top-1/2 right-2.5 size-4 -translate-y-1/2 text-muted" />
  </span>;
}
