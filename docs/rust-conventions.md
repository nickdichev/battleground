# Rust conventions

The rules this repo's Rust follows, each with its reason in plain words. The
first list is what the code already does; keep doing it. The second is what
the 2026-12-31 scan recommends adopting; those are proposals until decided
(see [scan-2026-12-31.md](scan-2026-12-31.md)).

## Followed today

**Concurrency**

- **No async runtime.** Do not add tokio, or any executor, to the app, `bgr`
  or the library crates. *The same library code must run on gpui's executor
  in the app and under `block_on` in `bgr`. A second runtime means extra
  threads and shutdown bugs, and code that needs tokio panics at run time
  here, not at compile time.*
  One tokio remains in `Cargo.lock`, through gpui's wasm-only
  `wasm-bindgen-futures`; it is in no target we build, so a `cargo tree
  --workspace --target all` that finds it is not a violation.
- **`async fn` in libraries may only wait on channels and `async-io`
  timers.** Blocking work (process I/O, sockets) goes on a named
  `std::thread` that reports back over a channel. *An `await` that blocks
  would freeze the UI thread.*
- **Name every thread** and handle the spawn error. *Names show up in crash
  reports and debuggers.*
- **Never hold a `Mutex` guard across `.await`.** Take the lock, copy what
  you need, drop it, then await. *Otherwise the executor can deadlock.*
- **Follow the documented lock order** (hcclient: the connection state, then
  a terminal's or subscription's lock), and write the order down when you add
  a lock. *Two threads taking two locks in opposite orders deadlock, and the
  compiler does not catch it.*
- **`.lock().unwrap()` is the accepted way to lock.** *If a thread panics
  while holding a lock, Rust marks the lock "poisoned" and `unwrap()` then
  panics in every thread that locks it. The convention is: a panic anywhere
  is fatal everywhere. That makes "no panics on background threads" a rule,
  below.*
- **No panicking operations on data from outside** on a thread that holds a
  shared lock: no `[..n]` string slicing, no `unwrap()` on parsed input.
- **libghostty objects never leave the main thread.** *They are `!Send`; the
  compiler enforces it. Hand plain data across instead (`TermFrame`).*
- **Unbounded channels only where the protocol bounds them** (hc's credit).
  *An unbounded queue grows without limit when the reader stalls.*

**Errors**

- **Libraries define a typed `Error` enum; binaries use `anyhow`.** *A
  library's caller must branch on the error (retry, undo, warn); a binary
  only prints it.*
- **The error says whether the action happened:** "nothing was sent", "may
  have happened", "permanent". *The UI undoes, warns or retries on this, and
  `bgr` picks exit code 75 from it.*
- **Do not flatten a typed error into a string** (`anyhow!("{e}")`). Use `?`
  and `.context(…)`. *`bgr` finds the exit code by walking the chain of
  causes; a flattened error becomes a plain failure.*
- **`.expect("why this cannot fail")`, not a bare `.unwrap()`,** outside
  tests, and only for a fact the code just established.

**Processes and `unsafe`**

- **Every `unsafe` block has a `// SAFETY:` comment directly above it** saying
  why it is sound. Keep `unsafe` to small libc calls. *`unsafe` turns off the
  compiler's checks; the comment is the review.*
- **Between `fork` and `exec` (`pre_exec`), call only async-signal-safe
  functions and never allocate.** *The child has a frozen copy of our heap;
  an allocation can deadlock it.*
- **Long-lived children run in their own process group with a watchdog.**
  Reuse `battleground-transport`; do not `Command::spawn` them. Never signal
  a group after its leader is reaped. *Orphaned processes; and process ids
  are reused.*
- **Dropping is an action.** Dropping a `Client`, `Terminal`, `Subscription`
  or `State` detaches, unsubscribes, kills a child or stops a thread. Think
  about who holds the last one.

**Data**

- **State documents are edited as `serde_json::Value`** inside an envelope
  `{"bg", "v"}`. Preserve unknown fields; never write a document with a newer
  `v`. *Old and new versions share the same documents. A derived struct would
  drop fields it does not know.*
- **Derived serde structs for outside input put `#[serde(default)]` on every
  field and keep unknown fields.** *A feed that adds or omits a field must
  not make records vanish.*
- **Operations on documents are pure and safe to apply twice.** *The write
  engine re-applies them after a conflict.*
- **Strings from other machines, documents, labels, sources and terminals
  are untrusted.** Strip control characters before printing or drawing
  (`state::clean`, `remote::clean`, `ctx::one_line`). *They can carry escape
  sequences that drive the user's terminal.*

**Code**

- **Edition 2024**, with let-chains (`if let … && let …`). The pinned
  toolchain matters.
- **Module (`//!`) and item (`///`) docs state the design and the caller's
  duties.** *It is how the next reader learns the invariants.*
- **Git dependencies are pinned by full `rev`.** *A branch can change under
  you.*
- **Lint clean is the bar:** `cargo clippy --workspace --all-targets -- -D
  warnings`, and again with `-p battleground --features screenshot`. The
  lint tables are in the root `Cargo.toml`; each crate opts in with
  `[lints] workspace = true`.
- **Declare shared dependencies once** in `[workspace.dependencies]` (and
  `version`, `edition`, `publish` in `[workspace.package]`). *One place to
  bump; no drift between crates.*
- **Gate screenshot-only items** with `#[cfg(feature = "screenshot")]`.
- **One format:** `rustfmt.toml` at the root; `cargo fmt --all --check` must
  pass. The commit that formatted the tree is in `.git-blame-ignore-revs`
  (`git config blame.ignoreRevsFile .git-blame-ignore-revs`).
- **Give every `#[allow]` and `#[ignore]` a `reason`.** *The lint table
  warns on a bare one.*
- **Pure decision functions with table tests** for stateful logic: a plain
  struct of observed facts, a function that decides, tests over cases (see
  `attention.rs`, and `new_focus` (`src/canvas/hosts_create.rs`)
  and `takes_keys` (`src/canvas/hosts.rs`)).

## Proposed

- **Say why next to each new dependency**, and remove it with its last use.
- **`#[expect(lint, reason = "…")]`, not a bare `#[allow]`.** *`expect`
  warns when the exception is no longer needed.* (Not adopted: the code has
  no `#[expect]` yet; today's rule is the `reason` above.)
- **`u32::try_from(x)`, not `x as u32`,** for sizes, ids and anything from
  the wire. *`as` silently truncates.*
- **`.get(i)`, not `[i]`,** when the index comes from outside the function.
  *An out-of-range index is a panic, and a panic in render ends the app.*
- **`saturating_add` and friends on numbers read from labels and documents.**
  *Integer overflow panics in debug builds.*
- **Enums, not string literals, for closed sets** (transport names, RPC
  error kinds, source topics). *The compiler then lists every place to
  update.*
- **Integration tests fail, not skip, when hc is required and missing.**
- **New functions under about 100 lines; new features in their own file.**
  *Agents work in parallel; smaller units mean fewer merge conflicts.*

The `[workspace.lints]` block in the root `Cargo.toml`:

```toml
[workspace.lints.rust]
unsafe_op_in_unsafe_fn = "deny"
unused_must_use = "deny"

[workspace.lints.clippy]
all = { level = "warn", priority = -1 }
dbg_macro = "deny"
todo = "deny"
unimplemented = "deny"
await_holding_lock = "deny"
await_holding_refcell_ref = "deny"
mem_forget = "deny"
large_futures = "deny"
undocumented_unsafe_blocks = "warn"
# Allowed for now: about 70 hits whose fix changes a signature (phase 6).
needless_pass_by_value = "allow"
trivially_copy_pass_by_ref = "allow"
unused_self = "allow"
unnecessary_wraps = "allow"
option_option = "allow"
ignore_without_reason = "warn"
allow_attributes_without_reason = "warn"
```

Left off on purpose:
`unwrap_used` (the lock convention), `indexing_slicing` (about 600 sites) and
the pedantic group as a whole (about 1,600 warnings, mostly documentation
and `must_use` noise).
