import { useId, useState, type FormEvent } from "react";

import { ArrowRight } from "lucide-react";
import { Button, fieldClass } from "./ui/Controls";
import { Notice } from "./ui/Notice";

export interface SubmitInput {
  name: string;
  gpu_count: number;
}

export function SubmitForm({ busy, onSubmit }: { busy: boolean; onSubmit: (input: SubmitInput) => void }) {
  const nameId = useId();
  const countId = useId();
  const [name, setName] = useState("");
  const [count, setCount] = useState("1");
  const [error, setError] = useState("");

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy) return;
    const label = name.trim();
    const cards = Number(count);
    if (!label) {
      setError("请输入任务名称。");
      return;
    }
    if (!Number.isSafeInteger(cards) || cards <= 0) {
      setError("GPU 卡数必须为正整数。");
      return;
    }
    setError("");
    onSubmit({ name: label, gpu_count: cards });
  }

  return (
    <form className="space-y-3" onSubmit={submit} noValidate>
      <label className="grid gap-1.5 text-sm font-medium" htmlFor={nameId}>
        任务名称
        <input className={fieldClass} id={nameId} value={name} onChange={(event) => setName(event.target.value)} required />
      </label>
      <label className="grid gap-1.5 text-sm font-medium" htmlFor={countId}>
        GPU 卡数
        <input className={fieldClass} id={countId} type="number" min={1} step={1} value={count}
          onChange={(event) => setCount(event.target.value)} required />
      </label>
      <Button type="submit" disabled={busy} className="w-full">提交任务 <ArrowRight aria-hidden="true" className="size-4" /></Button>
      {error && <Notice>{error}</Notice>}
    </form>
  );
}
