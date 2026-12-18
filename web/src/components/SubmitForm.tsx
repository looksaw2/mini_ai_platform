import { useId, useState, type FormEvent } from "react";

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
    <form className="submit-form" onSubmit={submit} noValidate>
      <label htmlFor={nameId}>
        任务名称
        <input id={nameId} value={name} onChange={(event) => setName(event.target.value)} required />
      </label>
      <label htmlFor={countId}>
        GPU 卡数
        <input id={countId} type="number" min={1} step={1} value={count}
          onChange={(event) => setCount(event.target.value)} required />
      </label>
      <button type="submit" disabled={busy}>提交任务</button>
      {error && <p role="alert" className="form-error">{error}</p>}
    </form>
  );
}
