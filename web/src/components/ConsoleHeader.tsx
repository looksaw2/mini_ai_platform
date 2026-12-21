import { ArrowUpRight, Box, Cpu, LogOut } from "lucide-react";
import type { ReactNode } from "react";
import { Button, buttonClass } from "./ui/Controls";

export function ConsoleNav({ username, onLogout }: { username?: string; onLogout: () => void }) {
  return (
    <nav className="flex min-h-16 items-center justify-between gap-4 border-b border-line" aria-label="控制台">
      <a className="inline-flex shrink-0 items-center gap-2.5 rounded-md font-semibold tracking-tight" href="#console-title">
        <img src="/mark.png" width={32} height={32} alt="" className="size-8" />
        Mini AI Platform
      </a>
      {username && <div className="flex min-w-0 items-center gap-1 sm:gap-3">
        <span className="truncate text-xs font-medium text-muted sm:text-sm">{username}</span>
        <Button type="button" variant="ghost" compact onClick={onLogout}>
          <LogOut aria-hidden="true" className="size-3.5" />退出登录
        </Button>
      </div>}
    </nav>
  );
}

export function ConsoleHero({ label, children, guest = false }: {
  label?: string; children?: ReactNode; guest?: boolean;
}) {
  return (
    <header className="hero-grid relative isolate grid min-h-52 items-center overflow-hidden rounded-3xl bg-ink p-6 text-white shadow-lg shadow-ink/10 sm:min-h-64 sm:p-9 lg:p-11">
      <div aria-hidden="true" className="pointer-events-none absolute top-1/2 right-[9%] -z-10 hidden size-36 -translate-y-1/2 place-items-center rounded-[2.5rem] border border-lime-accent/25 bg-forest/60 shadow-[0_0_0_18px_#a8dd7520,0_0_0_38px_#a8dd7510] sm:grid lg:right-[13%]">
        <Cpu strokeWidth={1} className="size-19 text-lime-accent" />
      </div>
      <div className="motion-safe:animate-enter">
        {label && <div className="mb-3 inline-flex items-center gap-2 text-sm font-medium text-lime-accent">
          <Box aria-hidden="true" className="size-4" />{label}
        </div>}
        <h1 id="console-title" className="text-3xl font-semibold tracking-[-0.045em] sm:text-5xl">GPU 任务调度</h1>
        {guest ? <>
          <p className="mt-3 mb-6 text-sm text-green-100/80">登录后选择集群并提交任务。</p>
          <a className={buttonClass("accent")} href="/api/v1/auth/login">
            登录或注册 <ArrowUpRight aria-hidden="true" className="size-4" />
          </a>
        </> : children}
      </div>
    </header>
  );
}
