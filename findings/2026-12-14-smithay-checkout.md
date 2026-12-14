---
status: reproduced
lane: de
device: any
kernel: n/a
author: Codex
ai_assisted: true
date: 2026-12-14
evidence:
  - cmd: "git ls-files tools/rabbiz-de/vendor/smithay"
  - cmd: "python3 tools/rabbiz-de/scripts/prepare_smithay.py"
  - cmd: "cargo tree --locked --workspace --manifest-path tools/rabbiz-de/Cargo.toml"
supersedes: []
---

# A fresh DE checkout needs the patched Smithay source

## Observed

At 148f118 the workspace patch points to an ignored directory. The local Smithay
tree differs from the cached 0.7.0 crate in the SHM hook removal predicate.
Preparing the source in separate temporary directories reproduced the local
patched module byte for byte. The host checks exercise no device hardware.

## Interpretation

An existing build tree conceals a missing checkout dependency. Core and Apps
can resolve without the compositor after the workspace split.

## Reproduce

In a fresh checkout run the preparation command above, then the locked tree
command. The first step checks the archive digest and changes the predicate
to remove the hook with the matching ID. A second run reuses the prepared tree.
