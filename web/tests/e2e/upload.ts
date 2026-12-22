import { expect, type Page } from "@playwright/test";

export async function uploadWorkload(page: Page, name: string, yaml: string) {
  const form = page.getByRole("region", { name: "新建任务" });
  await form.getByLabel("选择 YAML 文件").setInputFiles({
    name, mimeType: "application/yaml", buffer: Buffer.from(yaml, "utf8"),
  });
  await expect(form.getByRole("status").filter({ hasText: "已载入：" })).toHaveText(`已载入：${name}`);
  await expect(form.getByRole("textbox", { name: "Kubernetes YAML" })).toHaveValue(yaml);
}
