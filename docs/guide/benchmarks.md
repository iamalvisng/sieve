# Benchmarks

This page gives the machine, the versions, the repos and the method of each
number in the README. You can repeat each run.

## Setup

- Machine: Apple M1 Pro, 16 GB of memory, macOS 26.5.2.
- Binary: Sieve 0.1.0, a release build of `sieve-cli`.
- The numbers are re-measured on the release commit before each release.
- ripgrep: commit 3fce3b5bb0236da2df6d99672afb8a719642eca7 (111 files).
- vite: commit 10033218d239c927cdc375970b5741cce408e81b (1583 files).
- Each repo is a fresh shallow clone with no `sieve/` folder.

## Method

1. Cold build: run `sieve build .` on 3 fresh copies of the clone, with no `sieve/` folder. Report the median.
2. Warm build: run the same command again with no change. The number is the median of 5 runs.
3. `query` latency: 10 questions per repo, each run 3 times. That gives 30 timings. The number is the wall time of one `sieve query` process. Report the median and the maximum.
4. Answer size: count the bytes of `sieve query "<question>" --source`. Count the bytes of every distinct file the output names. Compare the two totals. This is not tokens. It is not an agent session.
5. Exact cross-file calls: `scripts/oracle/ts-calls.mjs` lists the call rows that the TypeScript compiler resolves in vite. `scripts/oracle/compare.mjs` checks each Extracted cross-file call edge and reports two counts. Count 1 keys on (source file, target file, name). Count 2 is the gate: the oracle row line must fall inside the span of the Sieve edge's source node. Sieve found 1,272 such edges in vite, and all 1,272 match. Barrel re-exports resolve. The build and ask times in items 1 and 2 are from the 0.1.1 release build, not re-measured after this change. Calls that stay Inferred are not counted.
6. The questions were written before the first run. No question was dropped. Medians move by a few ms because the times are 25 to 250 ms.

## Results

| Number | ripgrep | vite |
|---|---|---|
| Cold build | 0.73 s | 1.83 s |
| Warm build | 0.31 s | 0.80 s |
| `ask` median, max | 62 ms, 101 ms | 158 ms, 185 ms |
| Answer size against file size | 60,093 B against 3,068,726 B | 67,162 B against 806,930 B |

The 0.1.2 build, re-measured on 2026-10-08, gives a cold build median of 1.75 s (5 runs, spread 10.3%) and an `ask` median of 150 ms (5 questions, 15 timings). The table keeps the 0.1.1 figures, which used the documented method.

## The 20 questions

ripgrep:

1. how does ripgrep respect gitignore rules while walking directories
2. how are glob patterns compiled into a matcher
3. how does ripgrep decompress files before searching
4. how does the searcher detect binary files
5. how does ripgrep print search results with colors
6. how does ripgrep output results as JSON lines
7. how are command line flags parsed
8. how does the PCRE2 regex matcher work
9. how does ripgrep search files in parallel
10. how does ripgrep handle file type definitions like rust or python

vite:

1. how does vite resolve module imports
2. how does hot module replacement work
3. how does vite load and merge the config file
4. how does the dependency optimizer pre-bundle packages
5. how does the dev server handle requests with middlewares
6. how does vite process CSS and CSS modules
7. how does vite handle static assets and the public directory
8. how does the plugin container run plugin hooks
9. how does vite build for production
10. how does vite preview the production build

## Exact call links checked by an oracle

An oracle is an outside tool that resolves each call with a compiler or a
language server. The check compares every Extracted call link with the oracle
result. A link is wrong when the oracle names a different target. A link is
unverified when the oracle gives no single answer.

| Repo | Version | Extracted | Wrong | Unverified | Oracle |
|---|---|---|---|---|---|
| Sieve | b46aa8d | 11,995 | 0 | 65 (platform `cfg`, test fixtures) | rust-analyzer 1.100.1, rustc |
| ripgrep | 496a9db | 5,538 | 0 | 8 (platform `cfg`) | rust-analyzer 1.100.1, rustc |
| itertools | v0.15.0 | 394 | 0 | 0 | rust-analyzer 1.100.1, rustc |
| fd-find | 10.5.2 | 551 | 0 | 10 (platform `cfg`) | rust-analyzer 1.100.1, rustc |
| hyperfine | 2.0.0 | 400 | 0 (see below) | 5 (platform `cfg`) | rust-analyzer 1.100.1, rustc |
| tokei | 15.0.0 | 103 | 0 | 0 | rust-analyzer 1.100.1, rustc |
| just | 1.58.0 | 9,798 | 3 | 41 (platform `cfg`) | rust-analyzer 1.100.1, rustc |
| httpx | b5addb6 | 367 | 0 | 0 | scip-python 0.6.6 |
| black | 11cff13 | 1,161 | 0 | 2 | scip-python 0.6.6 |
| fzf | v0.74.5 | 1,434 | 0 | 72 | scip-go v0.2.7 |
| gin | v1.12.0 | 1,573 | 0 | 0 | scip-go v0.2.7 |
| caddy | v2.11.7 | 4,168 | 0 | 12 | scip-go v0.2.7 |
| jsoup | jsoup-1.23.2 | 2,501 | 0 | 46 | javac tree API, JDK 21.0.12+8 |
| commons-lang | rel/commons-lang-3.21.0 | 5,612 | 0 | 1 | javac tree API, JDK 21.0.12+8 |
| gson | gson-parent-2.14.0 | 3,211 | 0 | 304 | javac tree API, JDK 21.0.12+8 |
| markdig | 1.4.0 | 912 | 0 | 22 | Roslyn, .NET SDK 10.0.401 |
| serilog | v4.4.0 | 150 | 0 | 1 | Roslyn, .NET SDK 10.0.401 |
| CsvHelper | 33.1.0 | 2,189 | 0 | 23 | Roslyn, .NET SDK 10.0.401 |
| mockito-kotlin | v6.4.0 | 122 | 0 | 0 | kotlinc 2.4.21 (K2) |
| kotlinpoet | 2.4.0 | 704 | 0 | 25 (file not compiled) | kotlinc 2.4.21 (K2) |
| hoplite | v3.0.3 | 385 | 0 | 0 | kotlinc 2.4.21 (K2) |
| ktorm | v4.2.1 | 238 | 0 | 0 | kotlinc 2.4.21 (K2) |

The 3 wrong links in just had one cause: `cfg!(not(unix))` linked a test
function with the name `unix`. Sieve now reads no call in a macro like `cfg!`.
The table keeps the result from before the fix, because that was the first and
only blind check on just. fd-find, hyperfine and tokei were then checked blind
with the fix, with 372, 290 and 103 links. The table shows their count of today.
All seven repos were then used to build the part that reads other crates. A blind
check of that part on two more repos gave 1,644 exact links and 0 wrong.

rust-analyzer can miss a call. When it has no answer for an exact Rust link,
`rs-confirm.py` asks the compiler. For hyperfine, rust-analyzer has no answer
for 51 of the 400 links, so read that row with care: the compiler confirms 46
of them, and 5 are code for another platform.

### Rust calls that Sieve finds and misses

Wrong links are one half. The other half is the calls with no link. This table
counts each call in the code that leads to one function of the repo.

| Repo | Calls | Exact, 0.2.12 | Exact now | Right guess | Wrong guess | No link, 0.2.12 | No link now |
|---|---|---|---|---|---|---|---|
| just 1.58.0 | 12,200 | 11.5% | 95.7% | 63 | 29 | 10,510 | 430 |
| ripgrep 496a9db | 10,836 | 25.7% | 97.6% | 67 | 9 | 7,281 | 188 |
| Sieve b46aa8d | 15,789 | 75.3% | 99.3% | 39 | 0 | 2,578 | 79 |
| fd-find 10.5.2 | 901 | 30.9% | 96.6% | 3 | 0 | 565 | 28 |
| hyperfine 2.0.0 | 872 | 31.9% | 76.9% | 25 | 0 | 565 | 176 |
| tokei 15.0.0 | 241 | 44.4% | 55.2% | 20 | 32 | 130 | 56 |
| itertools v0.15.0 | 927 | 24.5% | 58.1% | 81 | 13 | 598 | 294 |

The numbers need the crate sources that Cargo keeps on the machine, because a
trait from another crate can take a call. Without them, or with
`SIEVE_NO_CRATES=1`, the exact share is 89.1% on ripgrep and 49.8% on fd-find.
No link is wrong in either case.

hyperfine, tokei and itertools hold more calls inside macros of their own,
where Sieve finds no link. The 32 wrong guesses on tokei name the right trait
method, but point at its declaration and not at its body. Code outside tests is
harder: 81.5% of those calls are exact on just, and 94.1% on ripgrep.

### React components

`scripts/oracle/ts-jsx.mjs` asks the TypeScript compiler for the target of each
JSX tag and each call. `scripts/oracle/jsx-compare.py` compares the exact links
with it. The repos are ant-design, bulletproof-react, chakra-ui, documenso,
excalidraw, mantine, outline, react-redux-realworld-example-app, refine,
taxonomy, twenty (three front-end packages) and umami.

| Check | Result |
|---|---|
| New exact links against 0.2.13, from tags and plain calls | 91,955 |
| Wrong | 0 |
| Exact links of 0.2.13 that are lost | 0 |
| Plain tags (`<Button>`) that name a component of the repo, with an exact link | 65,552 of 68,237 (96.1%) |
| Tags with a dot (`<Row.Cell>`), with an exact link | 9,072 of 13,511 (67.1%) |

Five of the repos were not seen before their first check: excalidraw, umami,
mantine, chakra-ui and twenty. That check found 0 wrong links in each. On excalidraw, the compiler could not open one package
before its build, so it confirmed one link only through the source condition of
the package. The same holds for some links of chakra-ui. A tag that names a
parameter (`({ icon: Icon }) => <Icon />`) has no fixed target, so the table
does not count it.

The table counts only the links that were new in 0.2.14. Older versions already
had wrong links on these repos, and the next section counts them.

### TypeScript and JavaScript calls

The same two scripts check each exact link, new and old. In 0.2.15 and before, a
function that calls its own parameter `save` had an exact link to another
function `save` of the file. Now the nearest declaration of the name decides.

| Repos | Right, 0.2.15 | Right now | Wrong, 0.2.15 | Wrong now |
|---|---|---|---|---|
| The 12 repos above | 131,662 | 132,896 | 99 | 0 |
| vuejs/core | 6,530 | 6,888 | 19 | 0 |
| eslint | 3,265 | 3,497 | 17 | 0 |
| prettier | 4,272 | 4,340 | 44 | 22 |

The last three repos were not seen before their one check. "Wrong" means that the
compiler does not confirm the link. Of the 22 on prettier, 17 go to the source of
a function where the compiler names its `.d.ts` file, 4 stand in Flow type syntax
that the compiler cannot read, and 1 was a wrong link of a method call. On eslint,
7 right links are guesses now, because the value of the variable is not plainly
one function.

An earlier check on trpc, nest and webpack found three faults, which are fixed. It also
found 14 wrong links of method calls `x.f()` in about 44,400 exact links. The next table
shows them fixed.

A method call `x.f()` had an exact link when the name of the class matched. Now the file
itself must prove the class of `x`. The table compares 0.2.16 with the new rule. "Lost" is a
right exact link that is a guess now.

| Repo | Right, 0.2.16 | Right now | Lost | Wrong method links, 0.2.16 | Now |
|---|---|---|---|---|---|
| The 12 repos above | 132,896 | 133,207 | 0 | 0 | 0 |
| webpack | 30,886 | 31,063 | 5 | 13 | 0 |
| nest | 8,455 | 8,629 | 0 | 2 | 0 |
| prettier | 4,340 | 4,352 | 4 | 1 | 0 |
| vuejs/core | 6,888 | 6,886 | 2 | 0 | 0 |
| eslint | 3,497 | 3,519 | 0 | 0 | 0 |
| trpc | 5,040 | 5,041 | 0 | 0 | 0 |
| pixijs | 3,337 | 3,359 | 0 | 0 | 0 |
| typeorm | 11,568 | 11,618 | 0 | 0 | 0 |
| three.js | 14,629 | 14,755 | 4 | 2 | 0 |
| Leaflet | 1,169 | 1,176 | 1 | 0 | 0 |
| fabric.js | 2,506 | 2,544 | 0 | 0 | 0 |
| playwright | 20,532 | 20,625 | 7 | 5 | 0 |

The last three repos were not seen before their one check. A first check on pixijs,
typeorm and three.js found no wrong link, but 44 lost links on three.js. They are fixed. The
compiler does not name a target for 5 of the exact method links (trpc 1, three.js 2,
Leaflet 2). The code of each one was read by hand, and each link is right. The 4 lost links on three.js
are of this kind too: they stand in a `function` that gets `this` from outside, for example
through `.bind(this)`.

### Links from the same-file name rule

Before the fix, the same-file name rule gave wrong Extracted links:

| Repo | Wrong | Extracted |
|---|---|---|
| Sieve | 254 | 4,622 |
| ripgrep 3fce3b5 | 173 | 938 |
| httpx b5addb6 | 1 | 324 |
| black 11cff13 | 20 | 833 |
| jsoup jsoup-1.23.2 | 140 | 1,522 |
| commons-lang rel/commons-lang-3.21.0 | 829 | 4,689 |
| gson gson-parent-2.14.0 | 23 | 1,543 |
| markdig 1.4.0 | 6 | 528 |
| serilog v4.4.0 | 7 | 264 |
| CsvHelper 33.1.0 | 1 | 188 |
| mockito-kotlin v6.4.0 | 4 | 17 |
| kotlinpoet 2.4.0 | 6 | 135 |
| hoplite v3.0.3 | 5 | 48 |

The oracle scripts are in `scripts/oracle/`. `rs-calls.py`,
`rs-compare.py` and `rs-confirm.py` check Rust, and `coverage.py` counts the calls with no link.
`rs-fuzz.py` compares the links with what random programs run. `py-calls.py` and `py-compare.py` check Python. `go-calls.py` and `go-compare.py` check Go. `JvCalls.java` and `jv-compare.py` check Java. `CsCalls` and `cs-compare.py` check C#. `KtCalls.kt`, `kt-calls.sh` and `kt-compare.py` check Kotlin.
`ts-calls.mjs` and `compare.mjs` check TypeScript.

## Refresh after an edit

Sieve refreshes the index before a query. This table shows the time of a 1-file refresh in seconds. The numbers are the median of 5 on an Apple M-series machine with a release build. The time is the time of `sieve query` minus the time of the same query with `--no-refresh`. Output is byte-identical to a full build on all 6 repos. A refresh with no change takes 0.03 to 0.17 s, unchanged. `SIEVE_TIMING=1` prints each phase to stderr.

| Repo | Files | Before | After |
|---|---|---|---|
| caddy v2.11.7 | 362 Go | 0.76 | 0.18 |
| commons-lang 3.21.0 | 629 Java | 1.46 | 0.62 |
| vite (the benchmarks commit) | 578 .ts of 1,583 | 0.85 | 0.34 |
| Sieve source | 193 .rs | 0.91 | 0.31 |
| gson 2.14.0 (held out) | 262 .java | 0.498 | 0.239 |
| fzf v0.74.5 (held out) | 90 .go | 3.073 | 0.250 |

The fzf "Before" time comes from a development build with a Go indexing cost that no release had. Against that build with only the Go fix, the refresh change alone takes fzf from 0.487 s to 0.250 s.

## Limits

- Sieve has not measured token savings in an agent session.
- The runs used one machine. Other machines give other times.
