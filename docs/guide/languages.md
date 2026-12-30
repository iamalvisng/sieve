# Languages

Sieve parses TypeScript, JavaScript, Python, Go, Java, Kotlin, Swift, PHP and R
natively. It parses 14 more with a generic parser, and reads script blocks in
Vue, Svelte and Astro files. Sieve picks a parser from the file extension.
There are three tiers.

## Native tier

| Language | Extensions |
|---|---|
| TypeScript | `.ts`, `.mts`, `.cts`, `.d.ts` |
| TSX | `.tsx` |
| JavaScript | `.js`, `.mjs`, `.cjs` |
| JSX | `.jsx` |
| Python | `.py`, `.pyi` |
| Go | `.go` |
| Java | `.java` |
| Kotlin | `.kt`, `.kts` |
| Swift | `.swift` |
| PHP | `.php` |
| R | `.r` |

## Breadth tier

| Language | Extensions |
|---|---|
| Clojure | `.clj`, `.cljs`, `.cljc`, `.bb` |
| Rust | `.rs` |
| C | `.c`, `.h` |
| C++ | `.cpp`, `.cc`, `.cxx`, `.hpp`, `.hh` |
| Ruby | `.rb` |
| C# | `.cs` |
| Scala | `.scala`, `.sc` |
| Elixir | `.ex`, `.exs` |
| Solidity | `.sol` |
| OCaml | `.ml`, `.mli` |
| Zig | `.zig` |
| Dart | `.dart` |
| Nix | `.nix` |
| Lua | `.lua` |

## Container tier

Sieve reads code inside `.vue`, `.svelte` and `.astro` files.

## Exact links

Exact links cover TypeScript, JavaScript, Rust, Python, Go, Java, C# and
Kotlin. Each language has its own scope, listed below. A call that Sieve
cannot prove stays Inferred. Swift, PHP, R and the breadth-tier languages
other than Rust and C# have no exact links.

For TypeScript and JavaScript, Sieve links imports across files with exact
results. An import can be relative, a `paths` or `baseUrl` name of the nearest
`tsconfig.json`, an `imports` name of `package.json`, or a package of your
workspace. These cover named imports, aliased imports
(`{ a as b }`), namespace imports (`* as ns` with `ns.fn()`) and default imports.
They also cover barrel re-exports: `export { x } from`, `export *`, default
re-exports, `export * as ns` and `export { x }`. ADR 0005 and ADR 0006 hold the rules.

A JSX tag is an exact link to its component. The component can be a function,
a class, or a wrapped one: `memo`, `forwardRef`, `styled`, `lazy`, `connect`,
a function with a name like `withRouter`, or any call that takes a function with
JSX in it. A component that the code gets as
a parameter (`({ icon: Icon }) => <Icon />`) gets no link.

Sieve marks a Rust, Python, Go, Java, C# or Kotlin call, and a TypeScript or JavaScript call, Extracted only when it proves one target. See
[Concepts](concepts.md#exact-links) and ADR 0007.

The scope of each language:

- Rust: a free function in the same file or the same crate (through the module tree and `use`), a function in another workspace crate, and `Type::f()` and `Self::f()` calls. A method call `x.f()` is exact when Sieve finds the type of `x`: from a written type, a call result, a field, a pattern, a closure parameter or a chain. Calls in the arguments of common macros such as `assert_eq!` count too. A `use` of another crate can bring a trait that takes the call. To know, Sieve reads the crate source that Cargo keeps on your machine, in the version of your `Cargo.lock`. With no lock file or no source, such a call is a guess. When no `Cargo.toml` covers a file, only a call to code in the same file can be exact. A method that comes from a trait, or stands behind a `cfg`, is then a guess, because another file can give the type a method with the same name.
- TypeScript and JavaScript: a plain call `f()`, and a function that is passed by name, link to the function that the nearest declaration of the name makes. A call of a parameter or of a local value is never exact. A name in another file is exact through the import. A method call `x.f()` is exact when the file proves the class of `x` (by `new X()`, by a written type or by `this`) and the class, or its parent in the same file, has the method. A call on a class of another file is a guess.
- Python: a name with one binding in the same file, and an import chain to one definition in another file (`import`, `from ... import`, relative imports and `__init__.py` re-exports).
- Go: a call whose scope has one binding in the same file, `pkg.F()` calls through imports and `go.mod`, and receiver types written in the code.
- Java: bare calls, `this` and `super` calls, static calls through imports, typed receivers and `new`.
- C#: bare and `this.` calls, calls on a local, a parameter or a primary constructor parameter, `new T()`, `base.M()`, `Type.M()`, field receivers, and a type reached through a `global using`.
- Kotlin: bare, `this.` and constructor calls across files, and calls on a typed value (`x.f()`), on an object or a companion (`Type.f()`) and `super.f()`.

For Rust, these calls stay Inferred or get no edge: a method call on a type
from another crate or on a type that Sieve cannot find, a call through a type
parameter or `dyn Trait`, `<T as Trait>::f()` and `Trait::f(x)`, a call that a
trait from a crate that Sieve cannot read could take,
a macro call, and code made by `include!` or a procedural macro.
A name with a `cfg` attribute on two definitions stays Inferred.

For Python, these calls stay Inferred or get no edge: a method call `x.f()`
on an unknown object, `self.f()`, `getattr`, `importlib`, a call to a function
with a decorator that can replace it, a name that the code binds more than once,
a module that uses `globals()`, `exec` or a module `__getattr__`, and a call to a
patched module attribute. A name from `from m import *` is exact only when the
star import has one clear result.

For Go, these calls stay Inferred or get no edge: an interface method call,
a call through a func value, and a call to a promoted method.

For Java, these calls stay Inferred or get no edge: a call to an interface or
abstract target, and any call in a repo with a Lombok annotation or a parse error
when a subtype can override the target.

For C#, these calls stay Inferred or get no edge: a call to an interface target,
and an extension method call.
A parse-error file adds text facts only.

Sieve links a Kotlin call `x.f()` on a typed value, a call `Type.f()` on an object or a companion,
and `super.f()` as exact when it proves one target. On ktorm v4.2.1, a repo the rules never saw before the run,
238 of 238 Extracted code links match the compiler and 0 are wrong.

For Kotlin, these calls stay Inferred or get no edge: a call to an interface,
abstract or `expect` target, a call on a call result (`a.b().f()`), a call where
a class override and its base function are both in the chain, a call inside a lambda
that the proof does not cover, a call on an anonymous object, a local function or class,
and any call in a `.kts` file. A repo with generated sources can stop more calls.
A parse-error file adds text facts only.

Sieve does not link these TypeScript and JavaScript cases as exact: a package outside the repo,
a workspace package whose `exports` name only built files, an alias that only a bundler config holds,
a member of an object (`Icons.spinner`, `Form.Item`), CommonJS, `export =`, and JavaScript barrel files for re-export
records. Do not treat these links as exact.

## Rename

`sieve rename` uses only the TypeScript and JavaScript links. See
[Rename](rename.md).

## Unsupported files

Sieve ignores a file with an extension that has no parser. `build -e`
warns and lists the supported extensions. `sieve impact` reports a changed file
that no parser claims.
