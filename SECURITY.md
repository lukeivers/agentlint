# Security Policy

## Trust Model

`agentlint` is a **read-only static analysis tool**:

- It parses source files and configuration manifests solely as data (`#![forbid(unsafe_code)]` across every crate).
- It never executes target code, build scripts (`build.rs`), proc-macros, compilers, or shell commands inside scanned repositories.
- It never follows symlinks during workspace discovery or manifest loading (`follow_links(false)`), and refuses to write through symlinks in `agentlint init --write` and `--write-baseline`.
- It never modifies files in target repositories unless explicitly invoked with `agentlint init --write` or `--write-baseline <path>`.

## Reporting a Vulnerability

If you discover a security issue (such as a panic/DoS on crafted input files, path traversal outside a workspace root, symlink escape, or terminal/markdown injection in diagnostic output), please open a **Private Security Advisory** via the repository's GitHub Security tab (`Security -> Advisories -> Report a vulnerability`) rather than posting an unpatched exploit publicly. Please include a minimal reproduction fixture and the `agentlint --version` output.
