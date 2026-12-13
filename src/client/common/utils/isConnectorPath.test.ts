import { describe, it, expect } from "bun:test";
import { isConnectorPath } from "./index";

describe("isConnectorPath", () => {
  it("matches each of the connector's paths", () => {
    for (const path of [
      "/.well-known/oauth-protected-resource",
      "/.well-known/oauth-protected-resource/mcp",
      "/.well-known/oauth-authorization-server",
      "/oauth/register",
      "/oauth/authorize",
      "/oauth/token",
      "/mcp",
    ]) {
      expect(isConnectorPath(path)).toBe(true);
    }
  });

  it("matches them in any case and with one trailing slash, as the server does", () => {
    expect(isConnectorPath("/OAuth/Authorize")).toBe(true);
    expect(isConnectorPath("/oauth/authorize/")).toBe(true);
    expect(isConnectorPath("/MCP/")).toBe(true);
  });

  it("rejects the app's own paths and near misses", () => {
    expect(isConnectorPath("/")).toBe(false);
    expect(isConnectorPath("/budgets")).toBe(false);
    expect(isConnectorPath("/oauth")).toBe(false);
    expect(isConnectorPath("/oauth/authorize//")).toBe(false);
    expect(isConnectorPath("/mcp/tools")).toBe(false);
    expect(isConnectorPath("/mcp-settings")).toBe(false);
    expect(isConnectorPath("/api/mcp")).toBe(false);
  });
});
