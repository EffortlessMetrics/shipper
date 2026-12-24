#!/bin/sh
set -eu

CDPATH='' cd -- "$(dirname -- "$0")"
export CARGO_NET_OFFLINE=true
command -v jq >/dev/null || { echo 'Install jq to read Cargo build output.' >&2; exit 1; }

# Cargo's own failure must stop the check before inspecting its output.
tree=$(cargo tree --offline --locked --color never --edges normal --target all --prefix none --format '{p}')
printf '%s\n' "$tree" | awk '
    $1 == "shipper" { facade = 1 }
    $1 == "shipper-core" { core = 1 }
    $1 ~ /^(shipper-cli|clap|indicatif)$/ && !seen[$1]++ { print "unexpected CLI dependency:", $1; bad = 1 }
    END {
        if (!facade || !core) print "expected the shipper facade and shipper-core"
        if (bad || !facade || !core) exit 1
    }
' >&2

cargo test --offline --locked
# Use the executable Cargo actually built, including with a custom target dir.
artifacts=$(cargo build --offline --locked --message-format=json-render-diagnostics)
consumer=$(printf '%s\n' "$artifacts" | jq -esr '
    [.[] | select(.reason == "compiler-artifact" and .target.name == "shipper-embedding-fixture")
     | .executable // empty]
    | if length == 1 then .[0] else error("expected a single embedding executable") end')

# Isolate the consumer from developer credentials and observe both Cargo
# entry points outside the workspace that the sample creates and removes.
scratch=$(mktemp -d "${TMPDIR:-/tmp}/shipper-embedding.XXXXXXXX")
trap 'rm -rf "$scratch"' EXIT
trap 'exit 1' HUP INT TERM
REAL_CARGO=$(command -v cargo)
export REAL_CARGO
export SHIPPER_FIXTURE_CALLS="$scratch/commands"
cat > "$scratch/cargo" <<'CARGO'
#!/bin/sh
set -eu
printf '%s\n' "${1:-missing}" >> "$SHIPPER_FIXTURE_CALLS"
if [ "${1:-}" != metadata ]; then
    echo 'The embedding example may only invoke cargo metadata.' >&2
    exit 1
fi
exec "$REAL_CARGO" "$@"
CARGO
chmod +x "$scratch/cargo"
export CARGO="$scratch/cargo" SHIPPER_CARGO_BIN="$scratch/cargo" PATH="$scratch:$PATH"
export CARGO_HOME="$scratch/home"
unset CARGO_REGISTRY_TOKEN CARGO_REGISTRIES_SHIPPER_EMBEDDING_FIXTURE_TOKEN
export NO_PROXY="127.0.0.1${NO_PROXY:+,$NO_PROXY}" no_proxy="127.0.0.1${no_proxy:+,$no_proxy}"
"$consumer"
printf 'metadata\nmetadata\nmetadata\n' > "$scratch/expected"
diff -u "$scratch/expected" "$SHIPPER_FIXTURE_CALLS"
echo 'Checked three cargo metadata calls and no other Cargo commands.'
