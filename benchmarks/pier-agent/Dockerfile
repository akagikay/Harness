# Linux builder for the harness binary the Pier adapter installs into a task
# container.
#
# Why this exists: tray-icon -> libappindicator -> gtk-sys, and gtk-sys's build
# script needs pkg-config plus the GTK3 headers, even though a headless
# `harness run` never starts a tray. The window/X11 stack also links libxdo
# (xdotool), so libxdo-dev is a link-time need, not just headers. A bare rust
# image therefore fails; this image just adds the system packages and nothing
# else. It carries no source: the repository is bind-mounted at /src by the
# build command in README.md, so the image stays small and cacheable.
#
# The tag matches the local toolchain (rustc 1.100.0); this repo has no
# rust-toolchain.toml, so an older rust image can reject crates the lockfile
# resolved under a newer cargo.
FROM rust:1.100-bookworm

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        libgtk-3-dev \
        libayatana-appindicator3-dev \
        libxdo-dev \
        pkg-config \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src
