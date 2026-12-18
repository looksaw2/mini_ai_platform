import { describe, expect, it } from "vitest";
import { readWebDevConfig } from "../runtime-config";

const valid = {
  WEB_HOST: "127.0.0.2",
  WEB_PORT: "4174",
  API_TARGET: "http://127.0.0.1:7283",
};

describe("Web development environment", () => {
  it("parses each value from the given environment", () => {
    expect(readWebDevConfig(valid)).toEqual({
      host: "127.0.0.2",
      port: 4174,
      apiTarget: new URL("http://127.0.0.1:7283"),
    });
  });

  it.each(Object.keys(valid))("rejects missing or blank %s", (name) => {
    for (const value of [undefined, "", " "]) {
      expect(() => readWebDevConfig({ ...valid, [name]: value })).toThrow(name);
    }
  });

  it.each([
    ["WEB_HOST", "http://localhost"],
    ["WEB_PORT", "1e3"],
    ["WEB_PORT", "65536"],
    ["API_TARGET", "file:///etc/fstab"],
    ["API_TARGET", "https://"],
  ])("rejects malformed %s", (name, value) => {
    expect(() => readWebDevConfig({ ...valid, [name]: value })).toThrow(name);
  });
});
