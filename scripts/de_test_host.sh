#!/usr/bin/env bash
# de_test_host.sh — M0 host gate: unit tests + golden check.
set -euo pipefail
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DE_DIR="$REPO_ROOT/tools/rabbiz-de"
python3 "$DE_DIR/scripts/prepare_smithay.py"

# Keep host tests hermetic: several DE tests resolve persisted keyguard and
# shell state through XDG_CONFIG_HOME. Never let a developer's live profile
# affect test results or be modified by a test run.
TEST_XDG_CONFIG="$(mktemp -d "${TMPDIR:-/tmp}/rabbiz-de-test-config.XXXXXX")"
trap 'rm -rf "$TEST_XDG_CONFIG"' EXIT
export XDG_CONFIG_HOME="$TEST_XDG_CONFIG"

# Plan §10: on macOS the smithay/Linux crates cannot build (libudev, libseat,
# gbm). Only the platform-neutral crates are host-testable; the full workspace
# is tested in the arm64 container.
python3 "$DE_DIR/scripts/check_seams.py"
python3 -B "$DE_DIR/scripts/test_seams.py"
cargo test --locked --workspace --manifest-path "$REPO_ROOT/tools/rabbiz-core/Cargo.toml"
HOST_CRATES=(-p de-ui -p de-apps -p de-config -p de-system -p de-sim)
case "$(uname -s)" in
  Darwin) cargo test --locked --manifest-path "$DE_DIR/Cargo.toml" "${HOST_CRATES[@]}" ;;
  *)      cargo test --locked --manifest-path "$DE_DIR/Cargo.toml" --workspace ;;
esac
cargo build --manifest-path "$DE_DIR/Cargo.toml" -p de-sim
"$DE_DIR/target/debug/de-sim" --scene all --check --golden-dir "$DE_DIR/tests/golden"
echo "host gate: PASS"
