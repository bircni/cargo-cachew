# Ubuntu with the tools for `test.sh`. Rust 1.90 still has the old layout of the target directory.
FROM ubuntu:24.04
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl gcc g++ make git libc6-dev python3 strace && rm -rf /var/lib/apt/lists/*
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal -c clippy --default-toolchain 1.101.0
ENV PATH=/root/.cargo/bin:$PATH
RUN rustup toolchain install 1.90.0 --profile minimal
RUN case $(uname -m) in aarch64) os=linux-arm ;; *) os=linux ;; esac; \
    curl -fsSL https://get.nexte.st/0.9/$os | tar xz -C /root/.cargo/bin
