// Loaded by p2mcp wrap pi. Configuration is scoped to this Pi process.
export default function (pi) {
  const required = (name) => {
    const value = process.env[name];
    if (!value) throw new Error(`p2mcp: missing ${name}; launch with p2mcp wrap pi`);
    return value;
  };
  const model = required("P2MCP_WRAP_PI_MODEL");
  const api = required("P2MCP_WRAP_PI_API");
  if (!["openai-completions", "openai-responses", "anthropic-messages"].includes(api)) {
    throw new Error("p2mcp: unsupported Pi API");
  }
  required("P2MCP_WRAP_PI_TOKEN");
  pi.registerProvider("p2mcp", {
    name: "p2mcp",
    baseUrl: required("P2MCP_WRAP_PI_BASE_URL"),
    apiKey: "$P2MCP_WRAP_PI_TOKEN",
    api,
    models: [{
      id: model,
      name: model,
      reasoning: false,
      input: ["text"],
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
      // Client bookkeeping budgets, not a claim about the external AI's capacity.
      contextWindow: 128000,
      maxTokens: 16384,
    }],
  });

  pi.on("before_provider_request", (event, ctx) => {
    if (ctx.model?.provider !== "p2mcp") return;
    const payload = event.payload;
    if (!payload || typeof payload !== "object" || Array.isArray(payload)) return;
    const metadata = payload.client_metadata;
    return {
      ...payload,
      client_metadata: {
        ...(metadata && typeof metadata === "object" && !Array.isArray(metadata) ? metadata : {}),
        thread_id: ctx.sessionManager.getSessionId(),
        cwd: ctx.cwd,
      },
    };
  });
}
