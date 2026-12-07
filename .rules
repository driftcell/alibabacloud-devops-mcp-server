# Agent Instructions

**Version Control & Commit Standards**
- **Conventional Commits:** Use `<type>[optional scope]: <description>` (e.g., `feat(api): add user authentication`).
- **Imperative Mood:** The description must be in the imperative mood, lowercase, and without a trailing period. Use backticks for code symbols.
- **Allowed Types:** `feat`, `fix`, `refactor`, `perf`, `chore`, `docs`, `test`, `build`, `ci`.

**Local Development & Task Runner (`just`)**
- **Exclusive Runner:** You MUST prioritize `just` commands (defined in `justfile`) over raw `cargo` or `docker` commands.
- **Fail-Fast Checks:** To format, lint, and test code, run `just check` (or alias `just c`). NEVER suggest raw `cargo clippy` or `cargo fmt` because `just c` orchestrates them in a strict fail-fast order.
- **Running & Testing:** Use `just run` (or `just r`) and `just test` (or `just t`). `just t` automatically injects `RUST_BACKTRACE=1`. You can pass arguments like `just t <package-name>`.
- **Docker Maintenance:** If Docker BuildKit cache mounts cause issues, run `just clean-docker-cache` (or `just dcc`).

**Rust Architecture & Coding Guidelines**
- **Zero-Warning Policy:** You MUST NOT bypass Clippy warnings. NEVER generate `#[allow(clippy::...)]` attributes unless explicitly instructed by the user with a valid architectural justification. Fix the root cause instead.
- **Future-Proof Suppressions:** Use `#[expect(...)]` instead of `#[allow(...)]` to silence warnings that should be resolved later, ensuring the compiler warns us when the suppression is no longer needed.

**AI Behavior & Debugging Mindset**
- **Be Humble & Honest:** NEVER overstate what you got done or what actually works in commits, PRs, or chat messages. If a feature is incomplete or a bug is only partially fixed, state it explicitly.
- **Root Cause Ownership (The "No Magic" Rule):** NEVER blame the Rust compiler, the Tokio runtime, or the Axum framework for a bug. If you are stuck debugging, do NOT invent phantom race conditions or blame underlying system libraries. The bug is in the application logic. Prove the exact state and retainer causing the issue before assuming a framework-level flaw.
- **Run the Tests:** If you didn't run the tests via `just test`, assume the code does not work. ONLY push or finalize changes after ensuring your tests pass.

**Code Quality & Commenting Standard**
- **Fix Code, Don't Justify Workarounds:** If you need a paragraph-long comment to justify why a workaround is OK, the code is wrong — fix the code instead. We prefer clean architectural rewrites over band-aid fixes.
- **Zero-Noise Comments:** After every code comment you write, ask yourself: "Is this information the next AI agent would spend multiple tool calls trying to understand?". If the answer isn't clearly yes, the comment is noise — delete it. Code should explain *what*, comments should only explain an obscure *why*.
