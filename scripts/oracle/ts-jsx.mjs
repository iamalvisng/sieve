// Oracle for JSX component uses and calls. Usage: node ts-jsx.mjs <repo> [folder...]
// The TypeScript compiler gives the target of each JSX tag that names a
// component (`<Button>`, `<ui.Button />`) and of each call, also a tagged
// template (html`..`). The script prints one JSON row
// per site: {src, line, form, tag, spec, kind, dst, name, starts}.
// form is jsx, call or arg (a name passed as a call argument).
// spec is relative, alias, package or outside for an imported name, else local.
// starts holds the start line and the name line of each declaration of the
// target. A site with no target in the repo has dst null, with the reason in kind.
// Each file uses the paths of the nearest tsconfig.json or jsconfig.json above
// it. A workspace package needs a link node_modules/<name> to its folder, as an install
// makes it: run link-workspaces.mjs first on a repo with no install.
// With folders, the script reads only the files in them. A repo with more than
// about 20,000 files needs them, and NODE_OPTIONS=--max-old-space-size=9000.
import fs from "node:fs";
import path from "node:path";
import { createRequire } from "node:module";

const ts = createRequire(import.meta.url)("typescript");
const root = fs.realpathSync(path.resolve(process.argv[2] ?? "."));
// Same list as SKIP_DIRS in crates/sieve-core/src/walk.rs, plus dot-directories.
const SKIP = new Set(["node_modules", "dist", "build", "_build", "out", "target",
  "vendor", "coverage", "__pycache__", "venv"]);
const EXT = /\.(ts|tsx|js|jsx|mjs|cjs|mts|cts)$/;

function walk(dir, out) {
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    const p = path.join(dir, e.name);
    if (e.isDirectory()) {
      if (!SKIP.has(e.name) && !e.name.startsWith(".")) walk(p, out);
    } else if (EXT.test(e.name) && !e.name.endsWith(".d.ts")) out.push(p);
  }
  return out;
}

const base = {
  allowJs: true,
  noEmit: true,
  skipLibCheck: true,
  jsx: ts.JsxEmit.Preserve,
  target: ts.ScriptTarget.ESNext,
  module: ts.ModuleKind.ESNext,
  // Each file has its own names. Without this, two plain scripts that declare
  // the same function share one symbol, and a call goes to the first file.
  moduleDetection: ts.ModuleDetectionKind.Force,
  moduleResolution: ts.ModuleResolutionKind.Bundler,
};
const configs = new Map();
function optionsFor(dir) {
  if (configs.has(dir)) return configs.get(dir);
  let found = base;
  const file = ["tsconfig.json", "jsconfig.json"].map((n) => path.join(dir, n)).find((f) => fs.existsSync(f));
  if (file) {
    const read = ts.readConfigFile(file, ts.sys.readFile);
    const host = { ...ts.sys, readDirectory: () => [] };
    const o = ts.parseJsonConfigFileContent(read.config ?? {}, host, dir).options;
    if (!o.paths && !o.baseUrl) {
      // A config with only references: take the paths of the first one that has them.
      for (const r of read.config?.references ?? []) {
        const f = path.resolve(dir, r.path);
        if (!f.endsWith(".json") || path.dirname(f) !== dir || !fs.existsSync(f)) continue;
        const x = ts.parseJsonConfigFileContent(ts.readConfigFile(f, ts.sys.readFile).config ?? {}, host, dir).options;
        if (x.paths || x.baseUrl) { Object.assign(o, x); break; }
      }
    }
    found = { ...base, baseUrl: o.baseUrl, paths: o.paths, pathsBasePath: o.pathsBasePath, customConditions: o.customConditions };
  } else if (dir !== root && dir.startsWith(root)) {
    found = optionsFor(path.dirname(dir));
  }
  configs.set(dir, found);
  return found;
}
const host = ts.createCompilerHost(base);
// The conditions of a package.json that TypeScript does not know, such as
// "source": they name the code of a package that needs a build first.
const KNOWN = new Set(["import", "require", "types", "default", "node", "browser", "development", "production", "module"]);
const own = new Map();
function ownConditions(text) {
  const name = text.split("/").slice(0, text.startsWith("@") ? 2 : 1).join("/");
  if (own.has(name)) return own.get(name);
  const file = path.join(root, "node_modules", name, "package.json");
  const found = new Set();
  const visit = (v) => {
    for (const [k, x] of Object.entries(v && typeof v === "object" ? v : {})) {
      if (!k.startsWith(".") && !KNOWN.has(k)) found.add(k);
      visit(x);
    }
  };
  if (!text.startsWith(".") && fs.existsSync(file)) visit(JSON.parse(fs.readFileSync(file, "utf8")).exports);
  own.set(name, [...found]);
  return own.get(name);
}
function resolve(text, file) {
  const options = optionsFor(path.dirname(file));
  const first = ts.resolveModuleName(text, file, options, host);
  if (first.resolvedModule || !ownConditions(text).length) return first;
  return ts.resolveModuleName(text, file, { ...options, customConditions: ownConditions(text) }, host);
}
host.resolveModuleNameLiterals = (names, file) => names.map((n) => resolve(n.text, file));

const folders = process.argv.length > 3 ? process.argv.slice(3) : ["."];
const program = ts.createProgram(folders.flatMap((f) => walk(path.join(root, f), [])), base, host);
const checker = program.getTypeChecker();
const rel = (f) => path.relative(root, f).split(path.sep).join("/");
const inRepo = (f) => !rel(f).startsWith("..") && !rel(f).includes("node_modules/");
const lineOf = (f, p) => f.getLineAndCharacterOfPosition(p).line + 1;

// How the file gets the name at the root of the expression.
function specOf(id, sf) {
  const sym = checker.getSymbolAtLocation(id);
  for (let n = sym?.declarations?.[0]; n; n = n.parent) {
    if (!ts.isImportDeclaration(n)) continue;
    const text = n.moduleSpecifier.text;
    if (text.startsWith(".")) return "relative";
    const to = resolve(text, sf.fileName).resolvedModule;
    if (!to || !inRepo(to.resolvedFileName)) return "outside";
    const viaPaths = !fs.existsSync(path.join(root, "node_modules", ...text.split("/").slice(0, text.startsWith("@") ? 2 : 1)));
    return viaPaths ? "alias" : "package";
  }
  return "local";
}

const FN = (x) => !!x && (ts.isFunctionLike(x) || ts.isClassLike(x));
function strip(e) {
  while (e && (ts.isAsExpression(e) || ts.isParenthesizedExpression(e) || ts.isSatisfiesExpression(e) || ts.isNonNullExpression(e))) e = e.expression;
  return e;
}
function kindOf(d) {
  if (ts.isParameter(d) || ts.isBindingElement(d)) return "param";
  if (ts.isClassLike(d)) return "class";
  if (ts.isFunctionLike(d)) return "function";
  if (ts.isVariableDeclaration(d) || ts.isPropertyAssignment(d) || ts.isPropertyDeclaration(d)) {
    const v = strip(d.initializer);
    if (FN(v)) return "function";
    if (v && ts.isCallExpression(v)) return `call:${v.expression.getText().slice(0, 40)}`;
    if (v && ts.isPropertyAccessExpression(v)) return "member";
    return `value:${v ? ts.SyntaxKind[v.kind] : "none"}`;
  }
  return ts.SyntaxKind[d.kind];
}

const rows = [];
function add(form, node, c, sf) {
  const access = ts.isPropertyAccessExpression(c);
  let top = c;
  while (ts.isPropertyAccessExpression(top)) top = top.expression;
  const row = { src: rel(sf.fileName), line: lineOf(sf, node.getStart()), form, tag: c.getText().slice(0, 60), spec: ts.isIdentifier(top) ? specOf(top, sf) : "local" };
  let sym = checker.getSymbolAtLocation(access ? c.name : c);
  if (sym && sym.flags & ts.SymbolFlags.Alias) sym = checker.getAliasedSymbol(sym);
  const all = (sym?.declarations ?? []).filter((d) => inRepo(d.getSourceFile().fileName));
  const d = all.find((x) => x === sym.valueDeclaration) ?? all[0];
  if (form === "arg" && !d) return;
  if (!d || ts.isSourceFile(d)) {
    if (form !== "arg") rows.push({ ...row, kind: "unresolved", dst: null });
    return;
  }
  addTo(row, d, all);
}

// Adds one row for a site whose target is the declaration d.
function addTo(row, d, all = [d]) {
  // `export { Card } from "./Card"` beside a type namespace `Card`: the
  // compiler merges the two and stops here, so take the value.
  if (ts.isExportSpecifier(d)) {
    let sym = checker.getExportSpecifierLocalTargetSymbol(d);
    if (sym && sym.flags & ts.SymbolFlags.Alias) sym = checker.getAliasedSymbol(sym);
    const real = sym?.declarations?.find((x) => !ts.isExportSpecifier(x) && !ts.isModuleDeclaration(x));
    if (real && inRepo(real.getSourceFile().fileName)) return addTo(row, real);
  }
  // `export default memo(Button)`: the export is a wrapper of Button.
  if (ts.isExportAssignment(d)) {
    let e = strip(d.expression);
    while (e && ts.isCallExpression(e)) e = strip(e.arguments[0]);
    let sym = e && ts.isIdentifier(e) && checker.getSymbolAtLocation(e);
    if (sym && sym.flags & ts.SymbolFlags.Alias) sym = checker.getAliasedSymbol(sym);
    const inner = sym?.declarations?.[0];
    if (inner && ts.isExportAssignment(inner) && inner !== d) return addTo(row, inner);
    if (inner && !ts.isSourceFile(inner) && inRepo(inner.getSourceFile().fileName)) {
      const isf = inner.getSourceFile();
      rows.push({ ...row, kind: "default-wrapper", dst: rel(isf.fileName), name: e.text, starts: [lineOf(isf, inner.getStart()), lineOf(isf, (inner.name ?? inner).getStart())] });
      return;
    }
  }
  const dsf = d.getSourceFile();
  const starts = all.filter((x) => x.getSourceFile() === dsf).flatMap((x) => [lineOf(dsf, x.getStart()), lineOf(dsf, (x.name ?? x).getStart())]);
  rows.push({ ...row, kind: kindOf(d), dst: rel(dsf.fileName), name: d.name?.getText() ?? null, starts: [...new Set(starts)] });
}

function visit(node, sf) {
  if (ts.isJsxOpeningLikeElement(node)) {
    const t = node.tagName;
    if (ts.isPropertyAccessExpression(t) || (ts.isIdentifier(t) && !/^[a-z]/.test(t.text))) add("jsx", node, t, sf);
  } else if (ts.isTaggedTemplateExpression(node)) {
    const c = node.tag;
    if (ts.isIdentifier(c) || ts.isPropertyAccessExpression(c)) add("call", node, c, sf);
  } else if (ts.isCallExpression(node)) {
    const c = node.expression;
    if (ts.isIdentifier(c) || ts.isPropertyAccessExpression(c)) add("call", node, c, sf);
    for (const a of node.arguments) if (ts.isIdentifier(a) || ts.isPropertyAccessExpression(a)) add("arg", a, a, sf);
  }
  ts.forEachChild(node, (n) => visit(n, sf));
}
for (const sf of program.getSourceFiles()) if (!sf.isDeclarationFile && inRepo(sf.fileName)) visit(sf, sf);
console.log(rows.map((r) => JSON.stringify(r)).join("\n"));
