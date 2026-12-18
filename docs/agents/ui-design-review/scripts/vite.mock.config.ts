/**
 * The repo's Vite config with /api sent to the mock API on MOCK_API_PORT, so
 * a mock run can sit beside a real dev server or another mock run. Run it
 * from the repository root (the base config's `root` is relative to it):
 *
 *   MOCK_API_PORT=3105 ./node_modules/.bin/vite \
 *     --config docs/agents/ui-design-review/scripts/vite.mock.config.ts --port 3100
 */
import { mergeConfig } from "vite";
import base from "../../../../vite.config";

const target = `http://localhost:${Number(process.env.MOCK_API_PORT) || 3005}`;

export default mergeConfig(base, {
  server: { strictPort: true, proxy: { "/api": { target } } },
});
