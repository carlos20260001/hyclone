# How bugs are fixed here

This applies to all code in this repository: Rust, monika, the loaders, the
scripts and the tests, whoever fixes the bug, a person or an AI agent. It
exists because brute-force fixing does more harm than good. Trying changes
until a test turns green hides the cause and weakens the tests. It also
moves the bug somewhere harder to find.

The method is the `diagnosing-bugs` skill (pinned in [SKILLS.md](SKILLS.md)) (a loop first, then ranked
hypotheses, a probe, a regression test, the fix, cleanup), applied to this
project as below. The source of truth for behaviour is the kernel sources
(`hyclone-deps/airos/src/system/kernel/`), not the C++ server or loader.

## The rules

1. **No fix without a reproduction.** Before changing code, have one command
   that goes red on *this* bug. If you cannot build one, stop and say what
   you tried; don't guess.
2. **No fix without a confirmed cause.** Write 3–5 ranked hypotheses, each
   with the prediction that would prove it. Test them with probes, one
   variable at a time. Fix only the one the evidence confirmed.
3. **The failing test comes first,** at the seam where the bug really
   happens, and you watch it fail. If there is no such seam, that is a
   finding: record it, and it usually means the fix is architectural.
4. **Fix the cause, at the level where it lives.** A local mistake gets a
   local fix. A wrong contract between components gets a design document
   first (see "When a fix needs a design").
5. **Tests are never weakened to pass** (no cheating):
   - no changed expectations, skips, `#[ignore]` or `cfg`-outs;
   - no shorter timeouts or fewer rounds;
   - no special cases for tests in production code;
   - no fewer cases in fuzz, Miri or loom.

   A test that is genuinely wrong may change only with a citation of the
   kernel source (file and function), stated in the commit and the report.
6. **A flaky test is a bug, not noise.** Never rerun it until it passes.
   Capture the failing run's output (`--no-fail-fast`, keep the log), then
   raise the reproduction rate until it can be debugged.
7. **Waits wait for events.** A test or a fix may wait for the event that
   defines the state: a readable pidfd, a futex, a port message, a reply.
   It may not sleep and retry, or poll a guessed condition with a deadline
   added to make it pass.
8. **Report only what you ran.** Every claim of "passes" comes with the
   command and its result line. Anything unverified is said to be
   unverified.

## What brute force looks like (forbidden)

Each of these happened, or nearly happened, in this project:

- **Retry loops and sleeps added to a test** so that a race "usually"
  passes. The thread-end bug (`docs/rust/architecture-thread-end-fix.md`)
  was first patched this way twice. Both patches were wrong: the first
  blamed thread-id reuse, and the second still failed 4 times in 30. The
  real cause was found only by a loop and a probe.
- **Raising timeouts or loop limits** until a slow or stuck path fits inside
  them.
- **Widening an assertion** to accept the wrong answer, for example "error
  or success".
- **Swallowing an error**: `let _ =`, `unwrap_or_default` or a catch-all
  `Err(_) =>` that hides the failure the test was catching.
- **A heuristic instead of a mechanism.** The loader once told nested
  servercalls from stale ones by stack address. Review found it misfiring
  in several ways; an explicit handler count replaced it.
- **"Try another approach"** without a hypothesis that the new approach
  tests.
- **A broad rewrite** to make one symptom go away.

If you notice yourself doing one of these, stop and go back to the loop.

## The procedure

1. **Capture the symptom exactly:** the test name, the assertion and the
   output of the failing run. For a flake, the failing run's output, not a
   later green run.
2. **Build the loop** (Phase 1). From fastest to slowest:
   - one test alone in its own binary (`cargo test -p <crate> --test
     <file> <name>`), looped in the gates container;
   - a throwaway test file named `debug_<tag>_*.rs` that drives the code
     path N times and counts the symptom;
   - a guest program in `tests/guest/programs/` run by its runner;
   - one kernel-suite test (`tests/guest/kernel_behaviour.sh <install>
     <prefix> <test>`);
   - the differential harness (Rust server against C++ server, where parity
     is the question);
   - a fuzz target with the crash input.

   Tighten it until it is red-capable, deterministic (or at a pinned, high
   reproduction rate) and takes seconds.
3. **Minimise:** cut steps one at a time until every remaining one is needed
   for the red.
4. **Hypothesise:** 3–5 ranked, falsifiable hypotheses. Rule out the ones
   the loop already disproves, and say how.
5. **Probe:** one probe per prediction, tagged `[DEBUG-<tag>]`. Look up the
   kernel's behaviour in its sources, and Linux's in its documentation or
   function names, rather than assuming it.
6. **Decide the level of the fix** (below). If it is architectural, write
   the design first.
7. **Write the regression test at the right seam.** Show it red, with the
   command and output. If you forced the red by mutating code, show the
   diff that proves the mutation landed.
8. **Fix, then show the test green.** Rerun the original loop: the
   unminimised scenario must no longer reproduce. For a former flake, at
   least 100 runs.
9. **Verify** with the matrix below.
10. **Clean up:** grep the debug tag to zero, delete throwaway files, and
    state the confirmed hypothesis in the commit message.

## When a fix needs a design

Write `docs/rust/architecture-<error>-fix.md` before any code when one of
these holds:

- the cause is a contract between components (server, loader, monika, the
  protocol) rather than one function;
- the same mistake can happen at several call sites;
- matching the kernel needs a change in more than one crate, or in monika;
- there is no correct seam for a regression test (rule 3);
- the obvious fix is a heuristic (a timing, an address, a guess).

The design document holds:

1. **The error:** the test, the assertion and the rate.
2. **The diagnosis:** the loop, its numbers, the hypotheses and how each was
   confirmed or ruled out.
3. **What the kernel promises:** files and functions in the pinned tree.
   Mark anything not yet checked as "to verify".
4. **The design:** the mechanism that makes the bug impossible, not one
   that makes it less likely.
5. **Milestones:** each with its "done when", regression tests first.
6. **How the work is done:** the roles below.

Example: `docs/rust/architecture-thread-end-fix.md`.

## Roles

- **Writer** (a subagent per milestone, in its own worktree). It gets the
  design document and these rules. It writes the failing test, shows it
  red, then fixes. It reports the commits, the red and green evidence,
  every test it changed with the reason, the new `unsafe` sites, and what
  it did not do.
- **Reviewer** (a different subagent, read-only). It works from the code
  and treats the writer's explanations as claims. It checks soundness (the
  `unsafe` fence, signal safety, the lock order, no lock across a wait),
  the kernel-parity claims against the sources, and that no test was
  weakened, including removed assertions in the diff. It gives findings
  with file:line, a scenario and a severity, and says whether anything
  blocks. Findings go back to the writer; this repeats until nothing
  blocks.
- **Verifier** (the main session). It audits the test diff itself, rebuilds,
  and runs the verification matrix on its own. It merges, and pushes only
  when the owner says so.

## Keeping parallel work in step

When several writers work at once, each in its own worktree, a change
that one of them makes (or that is merged, or that a review confirms or
refutes) can make another writer's work wrong without their knowing. The
verifier (the main session) keeps them in step:

1. **Notify on every merge and every verified fix.** As soon as a branch
   is merged into a shared branch (`koan`, or an integration branch such
   as `d0-server`), or a fix is verified, tell every running writer
   whose files, functions or assumptions it touches. Don't wait for
   them to find it at merge time.
2. **Notify when a claim changes.** When a review confirms or refutes
   something a writer was told (a cause, a kernel behaviour, a value in a
   golden), tell that writer at once, with the evidence. A brief that
   passed on another agent's report as fact is corrected the same way:
   name the claims that are unverified.
3. **What a notice says:**
   - **What changed:** the branch and commit, and the files and functions.
   - **What it means for them:** the helpers to reuse instead of writing
     their own (for example one shared guest-address check), the files
     not to edit, the ids or names already taken (a servercall number),
     the conflicts to expect and how to resolve them so both sides'
     behaviour is kept.
   - **What to do now:** carry on, rebase or merge, re-check a claim, or
     stop.
4. **Writers report overlap too.** A writer that finds it needs a file,
   or a fix, in another writer's area says so in its report, and doesn't
   edit it. The verifier routes it to the owner.
5. **Writers never act on another writer's word.** A notice from the
   verifier is an instruction; a claim in another agent's report is
   evidence to check, until a review has confirmed it.

## Verification matrix

What to rerun depends on what the fix touches. "All" means every row.

| Check | When |
|---|---|
| Gates: `cargo fmt --check`, clippy `-D warnings`, `cargo test --workspace --no-fail-fast` | always |
| The fixed test 100 times | the bug was a flake or a race |
| Miri (`tools/run-checks.sh miri`), loom, TSan | `unsafe`, atomics, locks or concurrency changed |
| `cargo deny` | dependencies or `vendor/` changed |
| Fuzz targets that reach the code (10 minutes for `servercalls`) | input parsing, servercalls or the protocol changed |
| Security suite (ctest `security`, `security_cxx`) | the server, `hyclone-auth` or permissions changed |
| Guest bash, loader checks, G1, the kernel suite (≥ the current count), restart | the loader, monika, the server or the guest ABI changed |

## Logging during a fix

Debug probes are temporary and tagged. Anything that stays follows the
logging rules: bounded, state changes only, stderr only
(`docs/rust/rules/bounded-logging.md`, `docs/rust/rules/disk-wear.md`).
