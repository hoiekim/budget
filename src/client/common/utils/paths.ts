/**
 * True when the path is the literal /api or a child of /api (/api/...).
 * Returns false for /api-anything (e.g. /api-key-detail SPA route).
 * Used by client sw.ts; the server's `is_api_path` (src/server/src/start.rs)
 * answers the same, so both layers agree.
 */
export const isApiPath = (path: string): boolean =>
  path === "/api" || path.startsWith("/api/");

/** The paths of the optional AI agent connector, as the server's `is_mcp_path` (src/server/src/server/mcp/mod.rs) has them. */
const CONNECTOR_PATHS = new Set([
  "/.well-known/oauth-protected-resource",
  "/.well-known/oauth-protected-resource/mcp",
  "/.well-known/oauth-authorization-server",
  "/oauth/register",
  "/oauth/authorize",
  "/oauth/token",
  "/mcp",
]);

/**
 * True when the server may answer the path with the connector's own page
 * rather than the app (any case, with one trailing slash or none). Used by
 * client sw.ts, which must not keep such a page as the app's offline copy.
 */
export const isConnectorPath = (path: string): boolean => {
  const lower = path.toLowerCase();
  const normalized = lower.length > 1 && lower.endsWith("/") ? lower.slice(0, -1) : lower;
  return CONNECTOR_PATHS.has(normalized);
};
