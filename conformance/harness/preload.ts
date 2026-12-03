/**
 * Runs once before the conformance test files. Removes the sandbox's own
 * proxy settings from this process, so the test client talks to the server
 * under test directly; the servers get a proxy of their own (see stack.ts).
 *
 * It also fails every test after which a fake was sent a request its real
 * service refuses (`upstreams/hub.ts`), even when the server coped with the
 * refusal: a global `afterEach`, so it covers every file.
 */
import { afterEach } from "bun:test";
import { describeViolations, takeContractViolations } from "./upstreams/hub";

for (const name of ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]) {
  delete process.env[name];
}
process.env.NO_PROXY = "*";
process.env.no_proxy = "*";

afterEach(() => {
  const violations = takeContractViolations();
  if (violations.length > 0) throw new Error(describeViolations(violations));
});
