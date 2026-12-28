// Makes the links that an install makes for the packages of a monorepo:
// node_modules/<name> for each package.json with a name. Usage: node link-workspaces.mjs <repo>
// Run it on a scratch clone only. It installs nothing.
import fs from "node:fs";
import path from "node:path";

const root = path.resolve(process.argv[2]);
function visit(dir, depth) {
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    if (!e.isDirectory() || e.name === "node_modules" || e.name.startsWith(".")) continue;
    const p = path.join(dir, e.name);
    const file = path.join(p, "package.json");
    if (fs.existsSync(file)) {
      const name = JSON.parse(fs.readFileSync(file, "utf8")).name;
      const link = name && path.join(root, "node_modules", ...name.split("/"));
      if (link && !fs.existsSync(link)) {
        fs.mkdirSync(path.dirname(link), { recursive: true });
        fs.symlinkSync(p, link, "dir");
      }
    }
    if (depth < 4) visit(p, depth + 1);
  }
}
visit(root, 0);
