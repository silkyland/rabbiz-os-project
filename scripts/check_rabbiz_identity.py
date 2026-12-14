#!/usr/bin/env python3
"""Check first-party registration, launcher and icon contracts without building Rust."""
import configparser
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PREFIX = "com.devded.rabbiz"


def audit(root):
    tools = root / "tools"
    share = root / "rootfs-overlay/usr/share"
    apps = share / "applications"
    icons = share / "icons/hicolor/scalable/apps"
    registry = (tools / "rabbiz-core/crates/rabbiz-config/src/identity.rs").read_text()
    for layer in ("core", "de", "apps", "sdk"):
        manifest = (tools / f"rabbiz-{layer}/Cargo.toml").read_text()
        expected = f"{PREFIX}.{layer}"
        if (f'[workspace.metadata.rabbiz]\nid = "{expected}"' not in manifest
                or f'pub const {layer.upper()}: &str = "{expected}";' not in registry):
            yield f"{layer}: expected {expected} in workspace metadata and Core"
    pairs = re.findall(r'^\s*([A-Z0-9_]+) => "([a-z][a-z0-9_]*)"(?: \| "[a-z0-9-]+")*,', registry, re.M)
    names = {slug for key, slug in pairs if key == slug.upper()}
    if not names or len(names) != len(pairs):
        yield "Core registry contains missing, duplicate or mismatched names"
    workspace = tools / "rabbiz-apps"
    members = set(re.findall(r'"crates/([^"]+)"', (workspace / "Cargo.toml").read_text()))
    expected = {"rabbiz-" + slug.replace("_", "-") for slug in names}
    if members - {"rabbiz-app-kit"} != expected:
        yield f"App membership differs from Core: {sorted((members - {'rabbiz-app-kit'}) ^ expected)}"
    actual = {p.stem for p in apps.glob(f"{PREFIX}.*.desktop")}
    ids = {f"{PREFIX}.apps.{slug}" for slug in names}
    if actual != ids:
        yield f"Unregistered or missing desktop entries: {sorted(actual ^ ids)}"
    groups = (root / "shell/Rabbiz/Desktop/AppCatalog.js").read_text()
    for slug in sorted(names):
        binary = "rabbiz-" + slug.replace("_", "-")
        app_id = f"{PREFIX}.apps.{slug}"
        if f'"{app_id}", "{binary}", "a21s-{binary[7:]}"' not in groups:
            yield f"{binary}: missing legacy catalog aliases"
        crate = workspace / "crates" / binary
        code = "\n".join(p.read_text() for p in (crate / "src").rglob("*.rs"))
        if not re.search(r"fn app_id\(&self\)\s*->\s*&'static str\s*\{\s*rabbiz_app_kit::identity::"
                         + slug.upper() + r"\s*\}", code):
            yield f"{binary}: expected Core ID {slug.upper()} in AppState"
        if not (icons / f"{app_id}.svg").is_file():
            yield f"{app_id}: missing icon"
        for stem in (app_id, binary):
            desktop = apps / f"{stem}.desktop"
            parser = configparser.ConfigParser(interpolation=None)
            parser.read(desktop)
            if "Desktop Entry" not in parser:
                yield f"{stem}: missing desktop entry"
                continue
            entry = parser["Desktop Entry"]
            if (entry.get("Exec", "").split()[:1] != [binary]
                    or entry.get("Icon") != app_id or entry.get("StartupWMClass") != app_id
                    or entry.getboolean("NoDisplay", fallback=False) != (stem == binary)
                    or entry.getboolean("Hidden", fallback=False)):
                yield f"{stem}: expected Exec={binary}, Icon/StartupWMClass={app_id}, only aliases hidden"
    mime = (root / "rootfs-overlay/etc/xdg/mimeapps.list").read_text()
    for stem in re.findall(r"(?:=|;)([^;\n=]+)\.desktop", mime):
        if stem in expected or (stem.startswith(PREFIX + ".") and stem not in ids):
            yield f"Invalid MIME desktop ID {stem}"


if __name__ == "__main__":
    errors = list(audit(ROOT))
    if errors:
        sys.exit("\n".join(errors))
    print("Rabbiz identity: workspaces, apps, desktop aliases, icons and MIME defaults OK")
