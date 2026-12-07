set default-list := true
set dotenv-load := true

alias c := check
alias r := run
alias t := test
alias dcc := clean-docker-cache

[group('dev')]
check:
    @echo ">> fmt"
    @cargo fmt --all -- --check
    @echo ">> clippy"
    @cargo clippy --all-targets --all-features -- -D warnings
    @echo ">> test"
    @just test

[group('dev')]
run profile="debug":
    @cargo run {{ if profile == "release" { "--release" } else { "" } }}

[group('dev')]
test package="":
    @RUST_BACKTRACE=1 cargo test {{ if package == "" { "--workspace" } else { "-p " + package } }} --all-features

[group('docker')]
clean-docker-cache:
    @docker builder prune --filter type=exec.cachemount -f
