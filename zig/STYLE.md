# Zig Style

This project adopts [TigerStyle](https://github.com/tigerbeetle/tigerbeetle/blob/main/docs/TIGER_STYLE.md)
**in full**. TIGER_STYLE.md upstream is the canonical rationale; this file is the
enforceable checklist, pinned to our toolchain (**Zig 0.16**, see `build.zig.zon`).

When this file and upstream disagree, upstream wins — open a PR to reconcile.

## Design goals (priority order)

1. **Safety**
2. **Performance**
3. **Developer experience**

Every stylistic rule serves these, in this order. Zero tolerance for technical
debt: solve it in design or implementation, never defer to production.

## Safety

Derived from NASA's Power of Ten.

- **Simple, explicit control flow only.** No recursion — every execution must be
  statically bounded.
- **Put a limit on everything** — loops, queues, buffers, retries. Unbounded is a
  bug. A loop with no upper bound must carry an assertion that proves it terminates.
- **Explicitly-sized types.** Use `u32` / `u64`, not `usize`, for anything that
  crosses a boundary or is persisted. `usize` only for indexing local memory.
- **Static allocation.** Allocate all memory at startup, from the allocator passed
  into `init`. No dynamic allocation or reallocation in steady state. Size every
  buffer/queue to its bound up front (`ensureTotalCapacityPrecise` at init, then
  never grow). An `alloc` on the hot path is a design error.
- **Handle every error.** No `catch unreachable` unless the error is genuinely
  impossible and you assert why. 92% of catastrophic failures come from mishandled
  non-fatal errors — treat error paths as first-class.
- **Declare variables at the smallest scope**, as close to use as possible.
  Minimize how many are live at once (avoids place-of-check / place-of-use bugs).
- **Run at your own pace.** Don't react synchronously to external events; batch and
  process them asynchronously at a bounded rate.
- **Zero unused padding.** Zero-initialize structs that get written to wire/disk;
  guard against buffer bleeds leaking uninitialized bytes.

### Assertions — minimum 2 per function

- Assert **arguments, return values, preconditions, postconditions, invariants**.
- Find **two independent paths** for each property and assert on both — positive
  space (what must hold) *and* negative space (what must never happen).
- **Split compound assertions:** `assert(a); assert(b);`, not `assert(a and b)`.
- Implications on one line: `if (a) assert(b);`
- Assert compile-time constant relationships as sanity checks.
- Assertions must stay **live in release builds** — build with `ReleaseSafe` (not
  `ReleaseFast`). An assertion compiled out is not an assertion.
- Assertions don't replace understanding; simulation/fuzz testing is the last line
  of defense, not the first.

### Functions

- **Hard limit: 70 lines** per function body. Longer means it's doing too much.
- Aim for an "inverted hourglass": few params, simple return type, real logic in
  the middle.
- Centralize branching/state mutation in parent functions; keep leaf/helper
  functions pure with primitive (non-`self`) arguments so the compiler can keep
  fields in registers and readers can spot redundant work.

## Performance

- **Optimize in design, before profiling.** The big wins come from mechanical
  sympathy, not micro-tuning.
- **Back-of-envelope first.** Four resources — network, disk, memory, CPU — each
  with bandwidth and latency. Optimize the slowest resource first, weighted by how
  often it's hit. Aim to be within ~90% of optimal.
- **Batch** to amortize network/disk/memory/CPU cost. Separate control plane from
  data plane; batching is what lets us keep dense assertions cheap.
- **Keep the CPU predictable** — big chunks of work, no zig-zagging. Extract hot
  loops into standalone functions with primitive arguments.
- Make performance assumptions **visible to the reader**; don't rely on the
  compiler to save an unclear formulation.

## Developer experience

### Naming

- `snake_case` for functions, variables, filenames. `TitleCase` for types.
  Otherwise follow the Zig style guide.
- Acronyms keep their capitalization: `HTTPState`, not `HttpState`.
- **Don't abbreviate.** (Only exception: primitive integer loop/matrix indices.)
- **Units/qualifiers go last**, in descending significance: `latency_ms_max`, not
  `max_latency_ms`. Groups and aligns naturally.
- Names carry meaning: `gpa: Allocator` vs `arena: Allocator` tells the reader
  whether `deinit` is expected.
- Pick related names of **equal length** for alignment: `source` / `target`, not
  `src` / `dest`.
- Prefix a helper with its caller to show call history: `read_sector` →
  `read_sector_callback`.
- Callbacks go **last** in the parameter list, mirroring control flow.
- Prefer nouns over participles for derived identifiers (`replica.pipeline`, not
  `replica.preparing`).
- Long-form CLI flags: `--force`, never `-f`.

### Function arguments

- Use an **options struct** when arguments could be confused. Any function taking
  more than one `u64` **must** use one.
- Thread dependencies positionally, general → specific (allocator, then tracer, …).
- If an argument can be `null`, name it so the call site reads clearly.

### Structure & ordering

- `main` first. In a struct: **fields, then types, then methods.**
- Promote a nested type to top-level once it gets complex.
- Sort alphabetically when there's no obvious order.
- Don't duplicate state or alias variables — single source of truth, so nothing
  desynchronizes.
- Pass values larger than 16 bytes as `*const` when you don't intend a copy (catches
  accidental stack copies).
- Prefer simpler return types — `void` > `bool` > `u64` > `?u64` > `!u64` — to keep
  complexity from going viral at call sites.
- Group each allocation with its `defer` (blank line around the pair) so leaks are
  visible.

### Off-by-one

- Treat `index` (0-based), `count` (1-based), `size` (× unit) as distinct kinds even
  though they're all integers.
- Make rounding intent explicit: `@divExact`, `@divFloor`, `div_ceil` — never a bare
  `/` on quantities where the edge case matters.

### Comments & commits

- Comments explain **why**, and **how** (especially in tests). Prose, not scribbles:
  space after `//`, capitalized, end with a period (end-of-line phrases may skip it).
- Commit messages are permanent documentation (PR descriptions vanish from
  `git blame`). Write them to inform.

## Formatting (non-negotiable)

- `zig fmt` is mandatory — CI-enforced.
- **4-space** indentation.
- **100-column hard limit.** Set an editor ruler. To wrap, add a trailing comma and
  let `zig fmt` do the rest.
- Braces on every `if` unless the whole statement fits on one line (defense against
  `goto fail;`-style bugs).

## Tests

- New logic ships with a test in the same file (Zig convention: `test` blocks next
  to the code).
- Use `std.testing.allocator` — it fails the test on a leak.
- Prefer fuzz tests (`std.testing.fuzz`) for parsers and anything touching untrusted
  bytes.

## Dependencies & tooling

- **Near-zero third-party dependencies.** Exactly ONE is sanctioned: `libxev`
  (mitchellh/libxev), a pure-Zig cross-platform event loop, pinned by tarball hash
  in `build.zig.zon` — see `docs/adr/0003`. Zig 0.16 ships no working evented
  `std.Io` backend, so the data plane needs an event loop and libxev is pure Zig,
  targets 0.16, and keeps caller-owned buffers (O(1) streaming). Any *further*
  dependency requires its own ADR. Dependencies are supply-chain, safety, and
  performance risk.
- Scripts are Zig (`scripts/*.zig`), not shell — portable and type-safe.
