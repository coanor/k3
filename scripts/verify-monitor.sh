#!/usr/bin/env bash
# Run the JACK recording and monitor checks without using the desktop audio server.
set -euo pipefail

cd "$(dirname "$0")/.."
export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
period=${1:-128}
case "$period" in
    32|64|128|256|512) ;;
    *) echo "Usage: $0 [32|64|128|256|512]" >&2; exit 2 ;;
esac

# Exercise the optimized callback used by the distributed binaries.
cargo test --release --locked -p k3-app --lib --no-run
runtime=$(mktemp -d)
export XDG_RUNTIME_DIR="$runtime" PIPEWIRE_RUNTIME_DIR="$runtime"
export XDG_CONFIG_HOME="$runtime/config" PIPEWIRE_REMOTE=pipewire-0
unset DBUS_SESSION_BUS_ADDRESS PIPEWIRE_QUANTUM PIPEWIRE_LATENCY PIPEWIRE_RATE
pipewire >"$runtime/pipewire.log" 2>&1 &
server=$!
cleanup() {
    kill "$server" 2>/dev/null || true
    wait "$server" || true
    rm -r -- "$runtime"
}
trap cleanup EXIT
for _ in {1..100}; do
    [[ -S "$runtime/pipewire-0" ]] && break
    sleep 0.05
done
if [[ ! -S "$runtime/pipewire-0" ]]; then
    cat "$runtime/pipewire.log" >&2
    exit 1
fi
for node in K3TestSink K3TestSource; do
    pw-cli create-node adapter "{
        factory.name = support.null-audio-sink
        node.name = $node
        node.description = $node
        media.class = Audio/Sink
        object.linger = true
        audio.position = [ FL FR ]
        adapter.auto-port-config = { mode = dsp monitor = true position = preserve }
    }"
done
pw-jack -p "$period" cargo test --release --locked -p k3-app --lib recorder::linux::tests::virtual_ \
    -- --ignored --test-threads=1 --nocapture
