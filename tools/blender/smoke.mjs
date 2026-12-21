import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { homedir } from "node:os";
import { join } from "node:path";
assert.equal(readFileSync(join(homedir(), "ferrix-smoke"), "utf8"), "isolated");
const client = new Client({ name: "ferrix-test", version: "1" });
await client.connect(
  new StdioClientTransport({ command: process.execPath, args: ["server.mjs"] }),
);
try {
  const { tools } = await client.listTools();
  assert.equal(tools.length, 13);
  const call = async (name, args = {}, fail = false) => {
    const r = await client.callTool({
      name: "blender_" + name,
      arguments: args,
    });
    console.log(name, r.content[0].text.slice(0, 250));
    assert.equal(Boolean(r.isError), fail);
    if (!fail) return JSON.parse(r.content[0].text);
  };
  const object = "Block";
  await call("scene");
  await call("primitive", {
    name: object,
    kind: "cube",
    size: 1,
    location: [3, 0, 1],
  });
  await call(
    "mesh",
    JSON.parse(execFileSync(process.execPath, ["prop.three.ts", "ring"])),
  );
  await call("transform", {
    object,
    location: [3, 0, 2],
    rotation: [0, 0, 0],
    scale: [1, 1, 1],
  });
  await call("modifier", { object, name: "Edge", kind: "BEVEL", amount: 0.1 });
  await call("remove_modifier", { object, name: "Ferrix Edge" });
  await call("geometry_nodes", { object: "ring", offset: 0.01 });
  await call("unwrap", { object, angle: 60 });
  await call("pack", { object, margin: 0.01 });
  await call("bake", { object, resolution: 32 });
  await call("weights", {
    object,
    group: "Left",
    vertices: [0, 1],
    weight: 0.7,
  });
  await call("facs", {
    object,
    group: "Left",
    offset: [0, 0, 0.2],
    channel: "mouthSmileLeft",
    value: 0.5,
  });
  const { path } = await call("export", { object });
  assert.equal(readFileSync(path).toString("ascii", 0, 4), "glTF");
  await call(
    "weights",
    { object, group: "Test", vertices: [999], weight: 1 },
    true,
  );
  await call(
    "modifier",
    { object, name: "Bad", kind: "SCRIPT", amount: 1 },
    true,
  );
  const scene = await call("scene");
  const block = scene.find((x) => x.name === object);
  assert.deepEqual(block.shapes, ["Basis", "mouthSmileLeft"]);
  assert.ok(block.uv.includes("Ferrix"));
  assert.deepEqual(block.modifiers, []);
  assert.ok(
    scene.find((x) => x.name === "ring").modifiers.includes("Ferrix extrusion"),
  );
} finally {
  await client.close();
}
