// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { SubmitForm } from "./SubmitForm";

afterEach(cleanup);

it("validates locally and keeps valid submissions typed", () => {
  const submit = vi.fn();
  render(<SubmitForm busy={false} onSubmit={submit} />);
  const button = screen.getByRole("button", { name: "提交任务" });
  fireEvent.click(button);
  expect(screen.getByRole("alert").textContent).toContain("任务名称");
  expect(submit).not.toHaveBeenCalled();

  fireEvent.change(screen.getByLabelText("任务名称"), { target: { value: "  模型训练  " } });
  fireEvent.change(screen.getByLabelText("GPU 卡数"), { target: { value: "1.5" } });
  fireEvent.click(button);
  expect(screen.getByRole("alert").textContent).toContain("正整数");
  expect(submit).not.toHaveBeenCalled();

  fireEvent.change(screen.getByLabelText("GPU 卡数"), { target: { value: "2" } });
  fireEvent.click(button);
  expect(submit).toHaveBeenCalledExactlyOnceWith({ name: "模型训练", gpu_count: 2 });
});

it("prevents a submission while another write is in progress", () => {
  const submit = vi.fn();
  render(<SubmitForm busy onSubmit={submit} />);
  const button = screen.getByRole<HTMLButtonElement>("button", { name: "提交任务" });
  expect(button.disabled).toBe(true);
  fireEvent.click(button);
  expect(submit).not.toHaveBeenCalled();
});
