// Run with Node 22.18+ or newer. Emit arguments for blender_mesh on stdout.
import {
  BoxGeometry,
  CylinderGeometry,
  TorusGeometry,
  SphereGeometry,
} from "three";
import { mergeVertices } from "three/addons/utils/BufferGeometryUtils.js";

const shapes = {
  crate: () => new BoxGeometry(1.5, 1.5, 1.5),
  drum: () => new CylinderGeometry(0.55, 0.55, 1.6, 24),
  ring: () => new TorusGeometry(0.7, 0.14, 12, 40),
  ball: () => new SphereGeometry(0.75, 24, 16),
};
const kind = process.argv[2] ?? "crate";
if (!Object.hasOwn(shapes, kind))
  throw Error("Choose crate, drum, ring or ball");
const source = shapes[kind as keyof typeof shapes]();
source.deleteAttribute("normal");
source.deleteAttribute("uv");
const mesh = mergeVertices(source.rotateX(Math.PI / 2).translate(0, 0, 1));
const triples = (values: ArrayLike<number>) =>
  Array.from({ length: values.length / 3 }, (_, i) => [
    values[3 * i],
    values[3 * i + 1],
    values[3 * i + 2],
  ]);
console.log(
  JSON.stringify({
    name: kind,
    vertices: triples(mesh.attributes.position.array),
    triangles: triples(mesh.index!.array),
  }),
);
