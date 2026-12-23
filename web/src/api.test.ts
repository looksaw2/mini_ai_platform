import { afterEach, expect, it, vi } from "vitest";
import { readKubePriorityClasses } from "./api";

afterEach(() => vi.unstubAllGlobals());

it("discovers and paginates PriorityClass names from the selected cluster", async () => {
  const fetchMock = vi.fn()
    .mockResolvedValueOnce(new Response(JSON.stringify([
      { group: "scheduling.k8s.io", version: "v1", resource: "priorityclasses", kind: "PriorityClass", namespaced: false, short_names: [], verbs: ["get", "list"] },
    ]), { status: 200 }))
    .mockResolvedValueOnce(new Response(JSON.stringify({
      items: [{ metadata: { name: "normal" } }], continue_token: "next", resource_version: "1",
    }), { status: 200 }))
    .mockResolvedValueOnce(new Response(JSON.stringify({
      items: [{ metadata: { name: "high" } }, { metadata: {} }], continue_token: null, resource_version: "1",
    }), { status: 200 }));
  vi.stubGlobal("fetch", fetchMock);

  await expect(readKubePriorityClasses("prod-west")).resolves.toEqual(["high", "normal"]);
  expect(fetchMock).toHaveBeenCalledTimes(3);
  expect(String(fetchMock.mock.calls[0][0])).toContain("/clusters/prod-west/resources");
  expect(String(fetchMock.mock.calls[1][0])).toContain("/resources/scheduling.k8s.io/v1/priorityclasses?limit=500");
  expect(String(fetchMock.mock.calls[2][0])).toContain("continue_token=next");
});

it("returns no classes if discovery lacks the PriorityClass resource", async () => {
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue(new Response("[]", { status: 200 })));
  await expect(readKubePriorityClasses("prod-west")).resolves.toEqual([]);
});
