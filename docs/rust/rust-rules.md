# Rust coding rules

These rules are an add-on to the C++-to-Rust porting skill this project
uses (`RealAdarsh/cpp-to-rust-skill`, pinned in [../SKILLS.md](../SKILLS.md), cloned at the repository root and
git-ignored): the skill gives the general porting checklists, and these
rules record what the antipattern hunt in [ANTIPATTERNS.md](ANTIPATTERNS.md)
actually found in this repository, plus the project's standing rules from
[HARDENING.md](HARDENING.md) and [ARCHITECTURE.md](ARCHITECTURE.md). Each
rule is worded to apply outside this project; its file says where it was
found here. In a review, read the diff against the table below and cite a
rule by its file name; a pass of the hunt reads the skill and this file
first. Layout: one file per rule under [`rules/`](rules/), each holding
both the **Don't** and the **Do instead** example, then **Why** and
**Sources**. Examples are minimal sketches: `lock(&m)` stands for taking a
mutex with the project's poison handling, and error handling is elided
where it is not the point. Where a rule states design guidance rather than
a fact of the language, its file says so. How a bug is fixed (a loop and a
confirmed cause first, never trial and error or weakened tests) is in
[../bug-fixing.md](../bug-fixing.md).

| Rule | File | Passes |
|---|---|---|
| **Ownership and shared state** | | |
| Design ownership first; share only what is really shared | [shared-ownership](rules/shared-ownership.md) | 1, 30, 32, 35 |
| Choose the shared-state type that fits; break cycles with `Weak` | [shared-state-types](rules/shared-state-types.md) | 3, 30, O7 |
| Move or borrow data instead of copying it | [needless-copies](rules/needless-copies.md) | 1, 5 |
| Pair acquire and release with a guard; keep `Drop` infallible; don't `Clone` a unique resource | [raii-guards](rules/raii-guards.md) | 3, 24, 30, 35 |
| **Concurrency** | | |
| Never hold a lock across a wait, blocking I/O or a second kind of resource | [no-lock-across-wait](rules/no-lock-across-wait.md) | 15, 16, 31, 32, 35 |
| When one operation is split across lock scopes, keep its steps in order | [keep-order-across-lock-scopes](rules/keep-order-across-lock-scopes.md) | 29, 32 |
| Teardown keeps what a waiter still needs; a stale answer never reaches a newer request | [teardown-and-stale-answers](rules/teardown-and-stale-answers.md) | 31, 32, 35 |
| Memory another process can write is hostile: no references into it, copy and re-check | [untrusted-shared-memory](rules/untrusted-shared-memory.md) | 32 |
| In a signal handler, use only async-signal-safe calls and atomics | [signal-handler-safety](rules/signal-handler-safety.md) | 34, 35 |
| **Untrusted input** | | |
| No panic reachable from untrusted input | [no-panic-on-untrusted-input](rules/no-panic-on-untrusted-input.md) | 3, 4, 5, 6, 7, 26 |
| Use `unwrap` and `expect` only for documented invariants; handle or propagate expected failure, never both | [unwrap-only-for-invariants](rules/unwrap-only-for-invariants.md) | — (external, fact-checked) |
| Bound every size, count, depth and per-client total before allocating or recursing | [bound-untrusted-sizes](rules/bound-untrusted-sizes.md) | 2, 23, 29, 30, 35, O6 |
| Convert integers with `TryFrom` or a named wrap; never a silent `as` | [lossy-casts](rules/lossy-casts.md) | 1, 9, 10, 33 |
| Check what an inherited or received handle is before adopting it | [check-adopted-handles](rules/check-adopted-handles.md) | 14, 17, 25, 29 |
| Parse in pure functions, apart from the I/O, and test them with hostile input | [parse-apart-from-io](rules/parse-apart-from-io.md) | 13 |
| In a retry loop, classify the error; never retry without making the next try different | [error-loops-that-spin](rules/error-loops-that-spin.md) | 14 |
| **`unsafe` and FFI** | | |
| Fence `unsafe` in one `sys` module behind narrow safe wrappers, each with a SAFETY comment | [unsafe-fenced-and-documented](rules/unsafe-fenced-and-documented.md) | 1, 2, 28, 35 |
| Keep a foreign address an integer; never cast it into a pointer of this process | [pointer-provenance](rules/pointer-provenance.md) | 23 |
| Write each shared definition once; generate the copies and assert they agree | [one-source-of-truth](rules/one-source-of-truth.md) | 20, 21, 22, 29 |
| **Types and API** | | |
| Keep fields private when they hold an invariant, above all behind `&mut` | [private-invariant-fields](rules/private-invariant-fields.md) | 5, 6, 29 |
| Use `Option`, enums and `Result`, not sentinels, bool parameters or status codes | [types-not-sentinels](rules/types-not-sentinels.md) | 2, 3, O8 |
| Give each kind of id, and each domain of a value, its own newtype | [newtype-ids](rules/newtype-ids.md) | 3, 27 |
| Return typed errors that keep their source; mark public error enums `#[non_exhaustive]` | [typed-errors](rules/typed-errors.md) | 2, 3, 6 |
| Use the standard library's function instead of writing it again | [std-not-hand-rolled](rules/std-not-hand-rolled.md) | 4, 5, 13, 35 |
| **Hygiene and gates** | | |
| A comment that states behaviour must be true; check it against the code or the system | [comments-match-code](rules/comments-match-code.md) | 12, 17, 29 |
| Delete code, exports and dependencies nobody uses, first those holding `unsafe` | [dead-code](rules/dead-code.md) | 1, 19, 22, 28 |
| Make a clean lint a gate; give every exemption a reason, and prefer `#[expect]` | [lint-gates-and-exemptions](rules/lint-gates-and-exemptions.md) | 8, 10, 11, 12 |
| **Tests** | | |
| A failing test reports every mismatch, and only the difference | [tests-report-every-failure](rules/tests-report-every-failure.md) | 7, 8 |
| Test past the smallest case and through the whole path, and see each test fail | [test-past-the-smallest-case](rules/test-past-the-smallest-case.md) | 17, 20, 21, 24, 25, 31 |
| **Logging and the disk** | | |
| Bound every log line a client, a loop or a lasting condition can repeat | [bounded-logging](rules/bounded-logging.md) | 33, 34 |
| Log to stderr, never sync per message, write state only when it changes, keep scratch on tmpfs | [disk-wear](rules/disk-wear.md) | 28, 33 |

Pass numbers refer to the [pass log](ANTIPATTERNS.md#pass-log); O6–O8 are
[open findings](ANTIPATTERNS.md#open-findings). Categories of the hunt
kept out of this list, because they are not general Rust coding rules:
forward compatibility of one file format (passes 18 and 19: follow the
format's own versioning), who may act on whose objects (pass 29: an
authorization policy), `execve` under a held pidfd (pass 26: an accepted
operating-system behaviour), and the checks of tool origins (Tools
considered).
