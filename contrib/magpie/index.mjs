import { execFile, spawn } from "node:child_process";
import { stat } from "node:fs/promises";
import { homedir, networkInterfaces } from "node:os";
import { isAbsolute, join, resolve } from "node:path";
import { promisify } from "node:util";

const provider = "p2mcp";
// Magpie builds the wire path under this base. The loader resolves the actual
// listener from the model and protocol before sending anything.
const baseURL = "http://127.0.0.1/v1";
const packages = {
  openai_responses: "@ai-sdk/openai",
  openai_chat: "@ai-sdk/openai-compatible",
  anthropic_messages: "@ai-sdk/anthropic",
  gemini_generate_content: "@ai-sdk/google",
};
const paths = new Map([
  ["/v1/responses", "openai_responses"],
  ["/v1/chat/completions", "openai_chat"],
  ["/v1/messages", "anthropic_messages"],
]);
const openConfig = "open-config";
const run = promisify(execFile);

function configPath() {
  if (process.env.P2MCP_CONFIG) return resolve(process.env.P2MCP_CONFIG);
  const base = process.env.XDG_CONFIG_HOME || "";
  return join(isAbsolute(base) ? base : join(homedir(), ".config"), "p2mcp", "p2mcp.toml");
}

function localListener(base, localAddresses) {
  const url = new URL(base);
  const host = url.hostname;
  return url.protocol === "http:" && (
    host === "localhost" || host === "[::1]" ||
    /^127\.(?:\d+\.){2}\d+$/.test(host) || localAddresses.has(host)
  );
}

async function readCatalog() {
  const path = configPath();
  const binary = process.env.P2MCP_BIN || "p2mcp";
  let stdout;
  try {
    ({ stdout } = await run(binary, ["--config", path, "config", "models"], {
      encoding: "utf8", timeout: 4000, maxBuffer: 1024 * 1024,
    }));
  } catch (error) {
    if (error.code === "ENOENT") throw new Error("p2mcp was not found. Install it or set P2MCP_BIN.");
    if (error.killed) throw new Error("Reading the p2mcp model configuration timed out.");
    throw new Error(`Could not read the virtual models in ${path}. Check the TOML and use a p2mcp build with 'config models'.`);
  }

  const localAddresses = new Set(Object.values(networkInterfaces()).flat().map(({ address, family }) =>
    family === "IPv6" ? `[${address}]` : address,
  ));
  const catalog = new Map();
  for (const route of JSON.parse(stdout)) {
    if (!localListener(route.base_url, localAddresses)) continue;
    if (!catalog.has(route.id)) catalog.set(route.id, new Map());
    const routes = catalog.get(route.id);
    if (!routes.has(route.protocol)) routes.set(route.protocol, route);
  }
  if (!catalog.size) throw new Error(`No virtual models with local listeners were found in ${path}.`);
  return catalog;
}

function requestRoute(url, body) {
  const gemini = /^\/v1\/models\/([^/]+):(streamGenerateContent|generateContent)$/.exec(url.pathname);
  if (gemini) {
    return {
      id: decodeURIComponent(gemini[1]),
      protocol: "gemini_generate_content",
      path: `/v1beta/models/${gemini[1]}:${gemini[2]}`,
    };
  }
  const protocol = paths.get(url.pathname);
  if (!protocol) throw new Error(`p2mcp does not serve ${url.pathname} through Magpie.`);
  const { model: id } = JSON.parse(typeof body === "string" ? body : new TextDecoder().decode(body));
  return { id, protocol, path: url.pathname };
}

async function openFile() {
  const path = configPath();
  if (!(await stat(path).catch(() => null))?.isFile()) {
    throw new Error(`p2mcp configuration file not found: ${path}`);
  }
  const program = { linux: "xdg-open", darwin: "open" }[process.platform];
  if (!program) throw new Error("Opening the p2mcp configuration requires Linux or macOS.");
  await new Promise((resolve, reject) => {
    const opener = spawn(program, [path], { detached: true, stdio: "ignore" });
    // Some desktop openers stay alive for as long as the editor does.
    const timer = setTimeout(resolve, 750);
    opener.unref();
    opener.once("error", (error) => {
      clearTimeout(timer);
      reject(new Error(`Could not launch ${program}: ${error.message}`));
    });
    opener.once("exit", (code, signal) => {
      clearTimeout(timer);
      if (code === 0) resolve();
      else reject(new Error(`${program} could not open ${path} (${signal ?? code}).`));
    });
  });
  return { message: `Sent ${path} to the system file opener.` };
}

export default async function p2mcpPlugin() {
  let catalog;
  async function listModels() {
    catalog = await readCatalog();
    return Object.fromEntries([...catalog].map(([id, routes]) => {
      const supported = Object.keys(packages).filter((protocol) => routes.has(protocol));
      const [npm, ...also] = supported.map((protocol) => packages[protocol]);
      return [id, {
        id, name: id,
        api: { id, url: baseURL, npm },
        also,
        capabilities: { toolcall: true, input: { text: true } },
      }];
    }));
  }

  return {
    config(config) {
      config.provider ??= {};
      config.provider[provider] = { name: "p2mcp", api: baseURL, passthrough: true, models: {} };
    },
    provider: {
      id: provider,
      async models(_provider, { auth }) {
        return auth?.key === provider ? listModels() : {};
      },
    },
    auth: {
      provider,
      single: true,
      methods: [{
        type: "api",
        keyless: true,
        label: "Import local virtual models",
        labels: { zh: "导入本机虚拟模型", "zh-TW": "匯入本機虛擬模型" },
        async authorize() {
          await listModels();
          return { type: "success", key: provider };
        },
      }],
      async loader(getAuth) {
        if ((await getAuth())?.key !== provider) return {};
        return {
          async fetch(input, init) {
            const url = new URL(input);
            const { id, protocol, path } = requestRoute(url, init.body);
            const routes = catalog ?? await readCatalog();
            const route = routes.get(id)?.get(protocol);
            if (!route) throw new Error(`p2mcp has no ${protocol} route for model ${id}.`);

            const headers = new Headers(init.headers);
            for (const header of ["authorization", "x-api-key", "x-goog-api-key", "cookie"]) {
              headers.delete(header);
            }
            if (route.token_env) {
              const token = process.env[route.token_env];
              if (!token) throw new Error(`Set ${route.token_env} in Magpie's environment for p2mcp.`);
              headers.set("authorization", `Bearer ${token}`);
            }
            if (url.searchParams.has("key")) url.searchParams.delete("key");
            return fetch(route.base_url + path + url.search, { ...init, headers, redirect: "error" });
          },
        };
      },
      async usage() {
        return {
          windows: [],
          actions: [{
            id: openConfig,
            label: "Open configuration file",
            labels: { zh: "打开配置文件", "zh-TW": "開啟設定檔" },
          }],
        };
      },
      async action(_getAuth, _provider, { id }) {
        if (id === openConfig) return openFile();
        throw new Error(`Unknown p2mcp action: ${id}`);
      },
    },
  };
}
