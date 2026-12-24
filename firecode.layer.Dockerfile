# letibot's guest layer, imported once and shared read-only by every VM of this project and its
# copies. `firecode.layer` stays the recipe; on a guest with this image each of its lines finds its
# work done.
#
# Built on the base the guest boots (firecode's scripts/base-image.sh makes firecode/rootfs:latest
# from it), and exported as a delta: the last stage is FROM scratch and holds only what this file
# adds, so the layer does not carry a second copy of the base.
#
#   docker build --network=host -f firecode.layer.Dockerfile -t letibot-layer:3 .
#   docker build --network=host --build-arg PREFETCH_REGISTRY=1 -f firecode.layer.Dockerfile \
#       -t letibot-layer:3 .        # also bake the crates.io registry for this Cargo.lock
#   firecode layer add letibot-layer:3 --project <letibot checkout>
#
# Rebuild after the base changes: the delta carries the base's dpkg status with its own packages
# added, and a stale one would hide packages a newer base installed.
#
# The vocabulary shards (~20 MB) are not baked. Tests look for them under $HOME/models, and the
# host's ~/models is the whole model store, so stage just the shards and mount them read-only:
#
#   v=~/.cache/firecode-vocab/models
#   mkdir -p $v/qwen3.8-flash-next $v/glm-5.3-flash
#   cp ~/models/qwen3.8-flash-next/Qwen3.8-Flash-Next-UD-Q6_K_XL-00001-of-00006.gguf $v/qwen3.8-flash-next/
#   cp ~/models/glm-5.3-flash/GLM-5.3-Flash-UD-Q4_K_XL-00001-of-00006.gguf $v/glm-5.3-flash/
#   firecode up --add-dir $v                  # read-only, at the same path in the guest
#   firecode in 'ln -sfn ~/.cache/firecode-vocab/models ~/models'

ARG PREFETCH_REGISTRY=0

FROM firecode/rootfs:latest AS build
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
ENV DEBIAN_FRONTEND=noninteractive
RUN dpkg-query -W -f '${binary:Package} ${Version}\n' | sort >/tmp/pkgs.before

# Build scripts, the adapters verifier and the tools/tui tests. Most are in the base already and
# are named so a base without them still yields a working layer. cmake and ninja build llama only.
RUN apt-get update; \
    apt-get install -y --no-install-recommends libsqlite3-dev pkg-config gcc libc6-dev git tmux \
        python3 ripgrep openssh-client cmake ninja-build

# The toolchain rust-toolchain.toml pins, complete, so nothing is fetched on first use. Under
# /usr/local because the work runs as uid 1000.
ARG RUST_VERSION=1.100.0
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo
RUN curl --proto =https --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --no-modify-path \
        --profile minimal --default-toolchain "$RUST_VERSION" \
        -c clippy -c rustfmt -t wasm32-unknown-unknown; \
    rm -rf "$RUSTUP_HOME/downloads" "$RUSTUP_HOME/tmp"; \
    "$CARGO_HOME/bin/cargo" --version | grep -F "cargo $RUST_VERSION "; \
    "$CARGO_HOME/bin/rustup" target list --installed | grep -Fx wasm32-unknown-unknown; \
    "$CARGO_HOME/bin/cargo" clippy --version; "$CARGO_HOME/bin/rustfmt" --version

# Wrappers rather than symlinks: a rustup proxy without RUSTUP_HOME looks in ~/.rustup, and
# `firecode exec` runs commands without a login shell, so the profile file alone is not enough.
RUN for t in cargo rustc rustdoc rustup rustfmt cargo-fmt cargo-clippy clippy-driver; do \
        printf '#!/bin/sh\n: "${RUSTUP_HOME:=/usr/local/rustup}" "${CARGO_HOME:=/usr/local/cargo}"\nexport RUSTUP_HOME CARGO_HOME\nexec /usr/local/cargo/bin/%s "$@"\n' "$t" >"/usr/local/bin/$t"; \
        chmod 0755 "/usr/local/bin/$t"; \
    done; \
    printf 'export RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo\n' \
        >/etc/profile.d/10-letibot-rust.sh

# The llama.cpp fork crates/llama/build.rs reads at its default path, built CPU-only. Its test
# vocabularies and docs are dropped (~130 MB); the build reads neither.
RUN mkdir -p /home/dead/Projects; \
    git clone --depth 1 https://github.com/deadtrickster/llama.cpp.git /home/dead/Projects/llama.cpp; \
    cd /home/dead/Projects/llama.cpp; \
    rm -rf models docs; \
    cmake -B build-glm -G Ninja -DCMAKE_BUILD_TYPE=Release -DGGML_CUDA=OFF -DLLAMA_CURL=OFF \
        -DLLAMA_BUILD_TESTS=OFF -DLLAMA_BUILD_EXAMPLES=OFF -DLLAMA_BUILD_SERVER=OFF; \
    cmake --build build-glm --target llama --parallel 8; \
    test -f build-glm/bin/libllama.so

# Optional: the registry for this Cargo.lock and every plugins/builtin/* lock, for a VM with no
# network. About 1 GB, so off by default.
ARG PREFETCH_REGISTRY
COPY . /src
RUN if [ "$PREFETCH_REGISTRY" = 1 ]; then \
        cd /src; \
        cargo fetch --locked; \
        for m in plugins/builtin/*/Cargo.toml; do cargo fetch --locked --manifest-path "$m"; done; \
        du -sh "$CARGO_HOME/registry" "$CARGO_HOME/git"; \
    fi; \
    rm -rf /src

# What this file added: files of new or changed packages, dpkg's own record of them, the loader
# cache, and the toolchain. Directories come along only as parents.
RUN dpkg-query -W -f '${binary:Package} ${Version}\n' | sort >/tmp/pkgs.after; \
    mkdir /delta; \
    comm -13 /tmp/pkgs.before /tmp/pkgs.after | cut -d' ' -f1 >/tmp/pkgs.new; \
    while read -r p; do \
        dpkg-query -L "$p" | while read -r f; do \
            if [ -L "$f" ] || [ -f "$f" ]; then cp -a --parents "$f" /delta; fi; \
        done; \
        cp -a --parents /var/lib/dpkg/info/"$p".* /delta; \
    done </tmp/pkgs.new; \
    cp -a --parents /var/lib/dpkg/status /var/lib/dpkg/alternatives /etc/alternatives \
        /etc/ld.so.cache /etc/profile.d/10-letibot-rust.sh /home/dead/Projects/llama.cpp /delta; \
    for t in cargo rustc rustdoc rustup rustfmt cargo-fmt cargo-clippy clippy-driver; do \
        cp -a --parents "/usr/local/bin/$t" /delta; \
    done; \
    echo "new or changed packages: $(tr '\n' ' ' </tmp/pkgs.new)"

FROM scratch
COPY --from=build /delta/ /
COPY --from=build --chown=1000:1000 /usr/local/rustup /usr/local/rustup
COPY --from=build --chown=1000:1000 /usr/local/cargo /usr/local/cargo
