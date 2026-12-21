// Stdio belongs exclusively to the MCP SDK. Blender owns the scene and session.
import { Server } from "@modelcontextprotocol/sdk/server/index.js";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import {
  CallToolRequestSchema,
  ListToolsRequestSchema,
} from "@modelcontextprotocol/sdk/types.js";
import { readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { createConnection } from "node:net";

const tools = JSON.parse(
  readFileSync(new URL("./ferrix_blender/tools.json", import.meta.url)),
);
const server = new Server(
  { name: "ferrix-blender", version: "0.1.0" },
  { capabilities: { tools: {} } },
);
const session = join(homedir(), ".ferrix-blender", "session.json");

async function call(params) {
  let endpoint;
  try {
    endpoint = JSON.parse(readFileSync(session, "utf8"));
  } catch {
    throw Error(
      "Open Blender and choose Ferrix > Start MCP in the 3D View sidebar.",
    );
  }
  const payload =
    JSON.stringify({
      token: endpoint.token,
      name: params.name,
      args: params.arguments ?? {},
    }) + "\n";
  if (Buffer.byteLength(payload) > 524288)
    throw Error("Request exceeds 512 KiB");
  return new Promise((resolve, reject) => {
    const socket = createConnection({ host: "127.0.0.1", port: endpoint.port });
    let data = "";
    socket.setEncoding("utf8");
    socket.setTimeout(120000, () =>
      socket.destroy(
        Error("Blender timed out. Check the scene before retrying."),
      ),
    );
    socket.on("connect", () => socket.write(payload));
    socket.on("error", reject);
    socket.on("data", (chunk) => {
      data += chunk;
      if (data.length > 1048576)
        socket.destroy(Error("Oversized Blender response"));
      if (data.includes("\n")) {
        socket.destroy();
        try {
          const result = JSON.parse(data);
          if (result.error) reject(Error(result.error));
          else resolve(result.value);
        } catch (err) {
          reject(err);
        }
      }
    });
    socket.on("close", () =>
      reject(Error("Blender disconnected. Check the scene before retrying.")),
    );
  });
}

server.setRequestHandler(ListToolsRequestSchema, () => ({ tools }));
server.setRequestHandler(CallToolRequestSchema, async ({ params }) => {
  try {
    const value = await call(params);
    return { content: [{ type: "text", text: JSON.stringify(value) }] };
  } catch (err) {
    return { isError: true, content: [{ type: "text", text: err.message }] };
  }
});
await server.connect(new StdioServerTransport());
