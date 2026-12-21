// The browser uses the scoped routes even when the optional legacy API is disabled.
const root = process.env.E2E_API_BASE_URL;
if (!root) throw new Error("Set E2E_API_BASE_URL for the current test fixture");
const cluster = process.env.E2E_SIM_CLUSTER ?? "simulation";
export const simulationApi = new URL(`/api/v1/clusters/${encodeURIComponent(cluster)}`, root).href;
