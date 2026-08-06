# Rust dev container for the daemon, TUI, proto, and relay crates (design doc §11.1).
# The iOS app is NOT built here — no iOS SDK exists on Linux; develop that natively on
# the Mac. Everything else is Linux-portable, so this is where containerized agentic
# dev happens. Mirrors the toolchain in Muk/ClaudeContainer's Dockerfile.rust.
FROM rust:latest

# System deps: sqlite (rusqlite bundles it, but the CLI is handy), mold linker for fast
# links, node (Forgejo actions + running Claude Code inside the container), and the
# usual build tooling.
RUN apt-get update && apt-get install -y --no-install-recommends \
        build-essential pkg-config libssl-dev \
        sqlite3 mold \
        curl git ca-certificates nodejs npm \
    && rm -rf /var/lib/apt/lists/*

# Rust components + a few cargo tools useful in the loop.
RUN rustup component add clippy rustfmt rust-analyzer rust-src \
    && cargo install cargo-nextest --locked || true

# Use mold as the default linker for snappier iterative builds (via the default gcc,
# which supports -fuse-ld=mold on Debian's toolchain).
RUN mkdir -p /root/.cargo && cat >> /root/.cargo/config.toml <<'EOF'
[target.x86_64-unknown-linux-gnu]
rustflags = ["-C", "link-arg=-fuse-ld=mold"]

[target.aarch64-unknown-linux-gnu]
rustflags = ["-C", "link-arg=-fuse-ld=mold"]
EOF

WORKDIR /workspace
