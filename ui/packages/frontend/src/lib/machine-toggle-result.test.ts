import { describe, expect, it } from "vitest";
import { parseToggleResponse } from "./machine-toggle-result";

function jsonResponse(body: unknown, ok = true): Response {
  return new Response(JSON.stringify(body), { status: ok ? 200 : 500 });
}

describe("parseToggleResponse", () => {
  it("reports the state the device says it is now", () => {
    void parseToggleResponse(
      jsonResponse({ success: true, pidEnabled: false }),
      "pidEnabled",
    ).then((r) => {
      expect(r.success).toBe(true);
      expect(r.value).toBe(false);
    });
  });

  it("carries no value when the body does not have the key", () => {
    void parseToggleResponse(
      jsonResponse({ success: true }),
      "pidEnabled",
    ).then((r) => {
      expect(r.success).toBe(true);
      expect(r.value).toBeUndefined();
    });
  });

  it("survives a body that is not JSON at all", () => {
    // E.g. an HTML error page from a proxy in front of the device.
    const response = new Response("<html>502</html>", { status: 200 });
    void parseToggleResponse(response, "pidEnabled").then((r) => {
      expect(r.success).toBe(true);
      expect(r.value).toBeUndefined();
    });
  });

  it("accepts a numeric flag as a boolean", () => {
    void parseToggleResponse(
      jsonResponse({ success: true, backflushOn: 0 }),
      "backflushOn",
    ).then((r) => {
      expect(r.value).toBe(false);
    });
  });

  it("reports the error body on a failure", () => {
    void parseToggleResponse(
      jsonResponse({ error: "not keeping up" }, false),
      "pidEnabled",
    ).then((r) => {
      expect(r.success).toBe(false);
      expect(r.error).toBe("not keeping up");
    });
  });
});
