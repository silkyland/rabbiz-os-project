#!/usr/bin/env python3
"""Enforce Core, DE and Apps dependency directions.

Rust's privacy does not stop one workspace crate from importing another, so
this is the seam check. It reads `cargo metadata` (no build) and fails when a
crate depends on something its row does not allow, or when the graph cycles.

Usage: python3 tools/rabbiz-de/scripts/check_seams.py [--manifest-path PATH]
"""

from __future__ import annotations

import argparse
import json
import subprocess
from pathlib import Path

# Lower layers first. A crate may only depend on the crates listed for it.
# Host-only crates (top block) build on macOS; the Linux/smithay crates
# (bottom block) build only in the arm64 container — same one-way rule.
ALLOWED: dict[str, set[str]] = {
    "de-api": set(),
    "de-design": {"de-api"},
    "de-paint": {"de-api", "de-design"},
    "de-ui": {"de-api", "de-config", "de-design", "de-paint"},
    "rabbiz-config": {"de-api"},
    "de-config": {"de-api", "rabbiz-config"},
    "de-sim": {"de-api", "de-config", "de-design", "de-paint", "de-ui"},
    "de-system": {"de-api", "de-config"},
    "de-apps": {"de-api", "de-config", "de-design", "de-paint", "de-system"},
    "de-backend": {"de-api", "de-render"},
    "de-protocols": {"de-api"},
    "de-render": {"de-api", "de-paint"},
    "de-core": {"de-api", "de-apps", "de-backend", "de-config", "de-design",
                "de-paint", "de-protocols", "de-render", "de-system", "de-ui"},
    "de-bin": {"de-apps", "de-backend", "de-config", "de-core", "de-system"},
    # Protocol smoke clients: standalone wayland-client binaries, no internal
    # deps (they talk to the compositor over the socket only).
    "de-smoke": set(),
}

CORE = {"de-api", "de-design", "de-paint", "rabbiz-config"}
KIT = "rabbiz-app-kit"


def packages(manifest: Path) -> list[dict]:
    out = subprocess.check_output(
        ["cargo", "metadata", "--no-deps", "--format-version", "1",
         "--manifest-path", str(manifest)], text=True,
    )
    return json.loads(out)["packages"]


def allowed(layer: str, name: str) -> set[str]:
    if layer == "apps":
        return CORE if name == KIT else CORE | {KIT}
    if name not in ALLOWED or (name in CORE) != (layer == "core"):
        raise SystemExit(f"seams: unknown {layer} crate {name}, check its workspace and ALLOWED")
    return ALLOWED[name]


def check(layers: dict[str, list[dict]]) -> int:
    paths = {}
    for layer, members in layers.items():
        for pkg in members:
            name = pkg["name"]
            if name in paths:
                raise SystemExit(f"seams: duplicate package {name}")
            paths[name] = Path(pkg["manifest_path"]).resolve().parent

    graph: dict[str, set[str]] = {}
    for layer, members in layers.items():
        for pkg in members:
            name = pkg["name"]
            permitted = allowed(layer, name)
            graph[name] = set()
            for dep in pkg["dependencies"]:
                # Cargo reports the package name even for renamed dependencies.
                target = dep["name"]
                if not dep.get("path") and target not in paths:
                    continue
                if (target not in permitted or not dep.get("path")
                        or paths.get(target) != Path(dep["path"]).resolve()):
                    raise SystemExit(f"seams: {layer}/{name} may not import {target} "
                                     f"from {dep.get('path')}, allowed {sorted(permitted)}")
                graph[name].add(target)

    # Cycle check: a dependency graph that points backwards is a seam bug even
    # when both edges are individually allowed.
    visiting: set[str] = set()
    done: set[str] = set()

    def visit(node: str, trail: list[str]) -> None:
        if node in done:
            return
        if node in visiting:
            cycle = " -> ".join(trail + [node])
            raise SystemExit(f"seams: dependency cycle: {cycle}")
        visiting.add(node)
        for dep in graph.get(node, ()):
            visit(dep, trail + [node])
        visiting.remove(node)
        done.add(node)

    for crate in graph:
        visit(crate, [])

    print(f"seams ok: {len(graph)} crates, one-way")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--manifest-path", type=Path,
                        default=Path(__file__).resolve().parents[1] / "Cargo.toml")
    args = parser.parse_args()
    tools = args.manifest_path.resolve().parents[1]
    return check({
        "core": packages(tools / "rabbiz-core/Cargo.toml"),
        "de": packages(args.manifest_path),
        "apps": packages(tools / "rabbiz-apps/Cargo.toml"),
    })


if __name__ == "__main__":
    raise SystemExit(main())
